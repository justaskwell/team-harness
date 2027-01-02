use super::*;
use serde_json::json;

const SESSION: &str = "11111111-1111-4111-8111-111111111111";
const USER: &str = "22222222-2222-4222-8222-222222222222";
const ORG: &str = "33333333-3333-4333-8333-333333333333";
const REMOTE: &str = "session_ABCDEFGHIJKLMNOPQRSTUVWX";

fn id(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn node(n: u32, kind: &str) -> Value {
    json!({"type":kind,"sessionId":SESSION,"cwd":"/qa","entrypoint":"cli",
        "userType":"external","version":"2.1.358","isSidechain":false,
        "uuid":id(n),"parentUuid":(n>1).then(||id(n-1))})
}

fn start() -> Vec<Value> {
    let mut status = node(1, "system");
    let url = format!("https://claude.ai/code/{REMOTE}");
    status["subtype"] = json!("bridge_status");
    status["url"] = json!(url);
    status["content"] = json!(format!(
        "/remote-control is active · Continue here, on your phone, or at {url}"
    ));
    vec![
        json!({"type":"mode","sessionId":SESSION,"mode":"normal"}),
        json!({"type":"permission-mode","sessionId":SESSION,"permissionMode":"dontAsk"}),
        json!({"type":"session-owner","sessionId":SESSION,"via":"login","accountUuid":USER,"organizationUuid":ORG}),
        json!({"type":"bridge-session","sessionId":SESSION,"ownerAccountUuid":USER,
            "ownerOrganizationUuid":ORG,"bridgeSessionId":"cse_ABCDEFGHIJKLMNOPQRSTUVWX","lastSequenceNum":0}),
        status,
        json!({"type":"api-request-route","sessionId":SESSION,"provider":"anthropic","credential":"test"}),
    ]
}

fn prompt(n: u32, turn: u32, text: &str, queued: bool) -> [Value; 3] {
    let mut user = node(n, "user");
    user["promptId"] = json!(id(turn + 100));
    user["turnPromptId"] = json!(id(turn + 100));
    user["turnOrigin"] = json!("human");
    user["origin"] = json!({"kind":"human"});
    user["promptSource"] = json!(if queued { "queued" } else { "typed" });
    if queued {
        user["queueSkipSlashCommands"] = json!(true);
    }
    user["turnPosition"] = json!({"promptIndex":turn,"turnIndex":turn});
    user["permissionMode"] = json!("dontAsk");
    user["message"] = json!({"role":"user","content":text});
    let mut request = json!({"type":"api-request","sessionId":SESSION,
        "params":{"model":"claude-example","tools":[]},"id":id(200+turn)});
    if turn > 1 {
        request["base"] = json!(id(199 + turn));
    }
    [
        json!({"type":"file-history-snapshot","messageId":id(n),"isSnapshotUpdate":false,
        "snapshot":{"messageId":id(n),"trackedFileBackups":{}}}),
        user,
        request,
    ]
}

fn reply(n: u32, turn: u32) -> Value {
    let mut row = node(n, "assistant");
    row["apiBlockIndex"] = json!(0);
    row["requestId"] = json!(format!("req_{turn}"));
    row["requestRef"] = json!(id(200 + turn));
    row["requestedModel"] = json!("claude-example");
    row["message"] = json!({"id":format!("msg_{turn}"),"role":"assistant","type":"message",
        "model":"claude-example","stop_reason":"end_turn","content":[{"type":"text","text":"Done"}],
        "usage":{"input_tokens":5,"output_tokens":4,"internal":"omit","server_tool_use":{"web_search_requests":0}}});
    row
}

fn check_rows(rows: &[Value]) -> Result<Option<Snapshot>> {
    let mut bytes = vec![];
    for row in rows {
        serde_json::to_writer(&mut bytes, row).unwrap();
        bytes.push(b'\n');
    }
    inspect(&bytes, SESSION, Path::new("/qa"), &account_key(USER, ORG))
}

fn snapshot(rows: &[Value]) -> Snapshot {
    check_rows(rows).unwrap().unwrap()
}

#[test]
fn requires_matching_bridge_before_any_submission() {
    let mut rows = start();
    for i in 0..5 {
        assert!(check_rows(&rows[..i]).unwrap().is_none());
    }
    let initial = snapshot(&rows[..5]);
    assert_eq!(initial.remote_digest, digest(REMOTE.as_bytes()));
    assert!(initial.turns.is_empty());
    assert_eq!(initial.queued, 0);
    for (i, key, bad) in [
        (1, "permissionMode", "bypassPermissions"),
        (2, "accountUuid", ORG),
        (2, "organizationUuid", USER),
        (2, "via", "api"),
        (3, "ownerAccountUuid", ORG),
        (3, "ownerOrganizationUuid", USER),
        (3, "bridgeSessionId", "cse_ABCDEFGHIJKLMNOPQRSTUVWY"),
        (3, "state", "disconnected"),
        (4, "session_id", USER),
        (4, "url", "https://claude.ai/code/session_other"),
        (4, "content", "Remote Control disconnected"),
        (4, "cwd", "/qa/."),
        (4, "entrypoint", "claude-desktop"),
        (4, "subtype", "device_verification"),
        (4, "deviceStatus", "verification_required"),
    ] {
        let mut changed = rows.clone();
        changed[i][key] = json!(bad);
        assert!(check_rows(&changed).is_err(), "{key}");
    }
    let mut disconnected = node(2, "system");
    disconnected["subtype"] = json!("bridge_status");
    disconnected["content"] = json!("Disconnected");
    rows.push(disconnected);
    assert!(check_rows(&rows).is_err());
    rows.remove(4);
    assert!(check_rows(&rows).is_err());
}

#[test]
fn terminal_thinking_and_wire_copies_cannot_prove_a_result() {
    let mut rows = start();
    rows.extend(prompt(2, 1, "test", false));
    rows.push(json!({"type":"api-request-blob","sessionId":SESSION,
        "message":{"role":"user","content":[{"type":"text","text":"wire copy"}]}}));
    let mut thinking = reply(3, 1);
    thinking["message"]["content"] = json!([{"type":"thinking"}]);
    rows.push(thinking);
    let pending = snapshot(&rows);
    assert_eq!(pending.turns.len(), 1);
    assert!(pending.turns[0].answer.is_none() && pending.turns[0].usage.is_none());
    let mut text = reply(4, 1);
    text["apiBlockIndex"] = json!(1);
    rows.push(text);
    let done = snapshot(&rows);
    let turn = &done.turns[0];
    assert_eq!(turn.prompt, "test");
    assert_eq!(turn.origin, "typed");
    assert_eq!(turn.answer.as_deref(), Some("Done"));
    assert_eq!(
        turn.usage,
        Some(json!({"input_tokens":5,"output_tokens":4}))
    );
    for (i, path, value) in [
        (7, "/origin/kind", json!("peer")),
        (7, "/promptSource", json!("queued")),
        (8, "/params/tools", json!([{"name":"read"}])),
        (10, "/message/content/0/type", json!("tool_use")),
        (
            11,
            "/message/usage/server_tool_use/web_search_requests",
            json!(1),
        ),
        (11, "/requestId", json!("other")),
        (11, "/message/id", json!("other")),
        (11, "/message/stop_reason", json!("max_tokens")),
        (11, "/apiBlockIndex", json!(0)),
        (11, "/parentUuid", json!(id(2))),
        (11, "/uuid", json!(id(1))),
        (11, "/requestRef", json!(id(500))),
        (11, "/isSidechain", json!(true)),
    ] {
        let mut bad = rows.clone();
        *bad[i].pointer_mut(path).unwrap() = value;
        assert!(check_rows(&bad).is_err(), "{path}");
    }
}

#[test]
fn interrupted_text_is_never_an_answer_and_needs_a_matching_stop() {
    let mut rows = start();
    rows.extend(prompt(2, 1, "begin", false));
    let mut thinking = reply(3, 1);
    thinking["message"]["content"] = json!([{"type":"thinking"}]);
    thinking["message"]["stop_reason"] = Value::Null;
    rows.push(thinking);
    let mut partial = reply(4, 1);
    partial["message"]["stop_reason"] = Value::Null;
    partial["isAbortedMidStream"] = json!(true);
    partial["apiBlockIndex"] = json!(1);
    rows.push(partial);
    let before = snapshot(&rows);
    assert!(!before.turns[0].interrupted && before.turns[0].answer.is_none());
    let mut marker = node(5, "user");
    marker["rowSource"] = json!("harness");
    marker["promptId"] = json!(id(101));
    marker["interruptedMessageId"] = json!("msg_1");
    marker["message"] =
        json!({"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]});
    rows.push(marker);
    let stopped = snapshot(&rows);
    assert_eq!(stopped.turns.len(), 1);
    assert!(stopped.turns[0].interrupted && stopped.turns[0].answer.is_none());
    rows[11]["interruptedMessageId"] = json!("msg_2");
    assert!(check_rows(&rows).is_err());
}

#[test]
fn dequeue_before_a_reply_is_still_pending_until_the_exact_next_input() {
    let mut rows = start();
    rows.extend(prompt(2, 1, "first", false));
    rows.push(json!({"type":"queue-operation","sessionId":SESSION,"operation":"enqueue","content":"next"}));
    rows.push(json!({"type":"queue-operation","sessionId":SESSION,"operation":"dequeue"}));
    rows.push(reply(3, 1));
    rows.extend(prompt(4, 2, "next", true));
    rows.push(reply(5, 2));
    for i in 10..=13 {
        assert_eq!(snapshot(&rows[..i]).queued, 1);
    }
    let done = snapshot(&rows);
    assert_eq!(done.queued, 0);
    assert_eq!(done.turns.len(), 2);
    assert_eq!(done.turns[1].origin, "queued");
    for i in [9, 10, 12] {
        let mut missing = rows.clone();
        missing.remove(i);
        assert!(check_rows(&missing).is_err());
    }
    rows[9]["content"] = json!("different");
    assert!(check_rows(&rows).is_err());
}

#[test]
fn reject_an_ambiguous_tail_or_changed_scope_after_completion() {
    let mut rows = start();
    rows.extend(prompt(2, 1, "first", false));
    rows.push(reply(3, 1));
    let mut bridge = rows[3].clone();
    bridge["lastSequenceNum"] = json!(10);
    rows.push(bridge);
    assert!(snapshot(&rows).turns[0].answer.is_some());
    for (i, key, value) in [
        (2, "accountUuid", ORG),
        (3, "ownerOrganizationUuid", USER),
        (3, "bridgeSessionId", "cse_abcdefghijklmnopqrstuvwx"),
        (5, "credential", "other"),
        (5, "sessionId", ORG),
        (5, "type", "unknown"),
    ] {
        let mut bad = rows.clone();
        let mut extra = bad[i].clone();
        extra[key] = json!(value);
        bad.push(extra);
        assert!(check_rows(&bad).is_err(), "{key}");
    }
    let mut bytes = serde_json::to_vec(&rows[0]).unwrap();
    let parse = |b: &[u8]| inspect(b, SESSION, Path::new("/qa"), &account_key(USER, ORG));
    assert!(parse(&bytes).is_err());
    bytes.pop();
    bytes.extend_from_slice(b",\"mode\":\"normal\"}\n");
    assert!(parse(&bytes).is_err());
}

// Replay the selected synthetic seven-turn experiment from stdin. This
// checks the native event shapes only. No account or file trust is implied.
#[test]
#[ignore = "requires the isolated seven-turn Claude Remote Control JSONL on stdin"]
fn replay_native_transcript() {
    use std::io::Read;
    let mut bytes = Vec::new();
    let limit = 16 * 1024 * 1024;
    std::io::stdin()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.len() as u64 <= limit);
    let find = |kind: &str| {
        bytes
            .split(|c| *c == b'\n')
            .filter_map(strict_json)
            .find(|r| r["type"] == kind)
            .unwrap()
    };
    let owner = find("session-owner");
    let first = find("system");
    let account = account_key(
        field(&owner["accountUuid"]).unwrap(),
        field(&owner["organizationUuid"]).unwrap(),
    );
    let session = field(&owner["sessionId"]).unwrap();
    let cwd = Path::new(field(&first["cwd"]).unwrap());
    let mut end = 0;
    for (i, line) in bytes.split_inclusive(|c| *c == b'\n').enumerate() {
        end += line.len();
        let checked = inspect(&bytes[..end], session, cwd, &account);
        assert!(checked.is_ok(), "row {}", i + 1);
        if i == 6 {
            let initial = checked.unwrap().unwrap();
            assert!(initial.turns.is_empty() && initial.queued == 0);
        }
    }
    let log = inspect(&bytes, session, cwd, &account).unwrap().unwrap();
    assert_eq!(log.queued, 0);
    assert_eq!(log.turns.len(), 7);
    assert_eq!(log.turns.iter().filter(|t| t.origin == "queued").count(), 2);
    assert_eq!(log.turns.iter().filter(|t| t.answer.is_some()).count(), 6);
    assert!(log.turns[1].interrupted && log.turns[1].answer.is_none());
}
