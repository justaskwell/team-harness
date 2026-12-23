use super::*;
use crate::mailbox::store::Store;
use cell_sdk::resources::Entry;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    future::ready,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use th_mailbox::{
    Call, Change, Command, Exchange, Known, Page, Profile, READ_SCAN, Reply, Withdrawal,
};

#[derive(Default)]
pub(super) struct Memory(
    Mutex<BTreeMap<String, Entry<Value>>>,
    Mutex<Option<String>>,
    Mutex<Option<String>>,
);

impl Memory {
    fn empty_page(&self, next: String) {
        *self.2.lock().unwrap() = Some(next);
    }

    fn fail_write(&self, prefix: &str) {
        *self.1.lock().unwrap() = Some(prefix.to_string());
    }
}

impl Store for Memory {
    fn get<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> impl Future<Output = Result<Option<Entry<T>>>> {
        ready(Ok(self.0.lock().unwrap().get(key).map(|entry| Entry {
            value: serde_json::from_value(entry.value.clone()).unwrap(),
            version: entry.version.clone(),
            expires_at: entry.expires_at,
        })))
    }
    fn put<T: Serialize>(
        &self,
        key: &str,
        data: &T,
        previous: Option<&str>,
        ttl: Option<u64>,
    ) -> impl Future<Output = Result<()>> {
        let mut rows = self.0.lock().unwrap();
        let existing = rows.get(key);
        if self
            .1
            .lock()
            .unwrap()
            .take_if(|name| key.starts_with(name.as_str()))
            .is_some()
            || existing.map(|r| r.version.as_str()) != previous
        {
            return ready(Err(Error::new(409, "mailbox_changed", "Stale version.")));
        }
        let next = Entry {
            value: serde_json::to_value(data).unwrap(),
            version: th_secrets::new_id().unwrap(),
            expires_at: existing.map_or_else(
                || ttl.map(|v| i64::try_from(now() + v).unwrap()),
                |r| r.expires_at,
            ),
        };
        rows.insert(key.to_owned(), next);
        ready(Ok(()))
    }
    fn remove(&self, key: &str, version: &str) -> impl Future<Output = Result<()>> {
        let mut records = self.0.lock().unwrap();
        if records.get(key).is_some_and(|e| e.version != version) {
            return ready(Err(Error::new(409, "mailbox_changed", "Stale version.")));
        }
        records.remove(key);
        ready(Ok(()))
    }
    fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        count: u64,
    ) -> impl Future<Output = Result<Page<String>>> {
        if let Some(next) = self.2.lock().unwrap().take() {
            return ready(Ok(Page {
                items: vec![],
                next_cursor: Some(next),
            }));
        }
        let rows = self.0.lock().unwrap();
        let mut remaining = rows
            .keys()
            .filter(|k| k.starts_with(prefix) && after.is_none_or(|a| k.as_str() > a));
        let items: Vec<_> = remaining
            .by_ref()
            .take(usize::try_from(count).unwrap())
            .cloned()
            .collect();
        let next_cursor = remaining.next().and_then(|_| items.last().cloned());
        ready(Ok(Page { items, next_cursor }))
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn id(i: usize) -> String {
    format!("10101010-0000-4000-8000-{i:012}")
}

fn peer(account: &str, device: usize) -> Profile {
    Profile {
        account_id: account.to_string(),
        device_id: id(device),
        peer_id: id(100 + device),
        revision: id(200 + device),
        name: format!("peer-{device}"),
        charter: "Inspect tests".into(),
        project: "demo".into(),
    }
}

fn api(db: &Memory, who: &Profile, command: Command, status: u16) -> Value {
    let mut headers = member(if who.account_id == "chen" {
        "owner"
    } else {
        "viewer"
    });
    headers.set("x-cell-user-id", who.account_id.as_bytes().to_vec());
    let body = Call {
        account_id: who.account_id.clone(),
        workspace_id: "team".into(),
        command,
    };
    let request = Request::new(
        Method::Post,
        "/v1/mailbox",
        None,
        None,
        headers,
        serde_json::to_vec(&body).unwrap(),
    );
    let response = block_on(crate::mailbox::handle(request, &setting, db)).unwrap_or_else(error);
    assert_eq!(response.status(), status);
    if status == 204 {
        assert_eq!(response.body(), b"");
        Value::Null
    } else {
        serde_json::from_slice(response.body()).unwrap()
    }
}

fn register(db: &Memory, p: &Profile) {
    api(db, p, Command::Register { profile: p.clone() }, 200);
}

fn message(sender: &Profile, recipient: &Profile, n: usize) -> Exchange {
    Exchange {
        request_id: id(300 + n),
        sender: sender.clone(),
        recipient: recipient.clone(),
        kind: "ask".into(),
        text: "Check a revision".into(),
        expires_at: now() + 600,
        version: 0,
        received: false,
        reply: None,
        reply_received: false,
        cancelled: false,
        retired: false,
    }
}

fn send(db: &Memory, who: &Profile, e: &Exchange, status: u16) -> Value {
    api(
        db,
        who,
        Command::Send {
            exchange: Box::new(e.clone()),
        },
        status,
    )
}

fn change(db: &Memory, p: &Profile, e: &Exchange, change: Change, status: u16) -> Value {
    api(
        db,
        p,
        Command::Update {
            key: e.key(),
            device_id: p.device_id.clone(),
            change,
        },
        status,
    )
}

fn known_item(p: &Profile, e: &Exchange) -> Known {
    let destination = (p.account_id != e.recipient.account_id
        || p.device_id != e.recipient.device_id)
        .then(|| {
            format!(
                "{:x}",
                Sha256::digest(format!(
                    "{}\0{}",
                    e.recipient.account_id, e.recipient.device_id
                ))
            )
        });
    let proof = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&e.original()).unwrap())
    );
    Known(
        e.request_id.clone(),
        e.version.max(1),
        destination,
        e.retired,
        proof,
    )
}

fn read(
    db: &Memory,
    p: &Profile,
    known: &[&Exchange],
    cursor: Option<String>,
    status: u16,
) -> Value {
    api(
        db,
        p,
        Command::Read {
            device_id: p.device_id.clone(),
            known: known.iter().map(|e| known_item(p, e)).collect(),
            cursor,
        },
        status,
    )
}

#[test]
fn account_device_and_current_grants_scope_every_exchange() {
    let db = Memory::default();
    let (a, b, owner) = (peer("alex", 1), peer("alex", 2), peer("chen", 3));
    for p in [&a, &b, &owner] {
        register(&db, p);
    }
    let msg = message(&a, &b, 1);
    send(&db, &owner, &msg, 403);
    send(&db, &a, &msg, 200);
    read(&db, &owner, &[&msg], None, 204);
    read(&db, &peer("alex", 4), &[&msg], None, 204);
    change(&db, &owner, &msg, Change::Check, 403);
    change(&db, &b, &msg, Change::Cancel, 403);
    api(&db, &owner, Command::Unregister { profile: b.clone() }, 403);
    let reply = Change::Reply {
        reply: Reply {
            text: "Evidence".into(),
            outcome: "answered".into(),
        },
    };
    change(&db, &a, &msg, reply.clone(), 403);
    assert_eq!(
        read(&db, &b, &[], None, 200)["items"][0]["request_id"],
        msg.request_id
    );
    change(&db, &b, &msg, reply, 200);
    change(&db, &a, &msg, Change::Ack { is_reply: true }, 200);
    api(&db, &b, Command::Unregister { profile: b.clone() }, 200);
    change(&db, &a, &msg, Change::Check, 409);
    read(&db, &b, &[], None, 204);
    api(&db, &b, Command::Register { profile: b.clone() }, 409);
    let newer = Profile {
        revision: id(900),
        ..b.clone()
    };
    register(&db, &newer);
    api(&db, &b, Command::Unregister { profile: b.clone() }, 200);
    send(&db, &a, &message(&a, &newer, 2), 200);
    change(&db, &a, &msg, Change::Check, 409);
}

#[test]
fn name_reassignment_permanently_requires_an_exact_peer_id() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    let c = Profile {
        name: b.name.clone(),
        ..peer("chen", 3)
    };
    let name = |p: &Profile| Command::VerifyName { profile: p.clone() };
    register(&db, &a);
    register(&db, &b);
    register(&db, &b);
    api(&db, &a, name(&b), 200);
    api(&db, &b, Command::Unregister { profile: b.clone() }, 200);
    register(&db, &c);
    let response = api(&db, &a, name(&c), 409);
    assert_eq!(response["name"], "mailbox_name_reused");
    let pair = |p: &Profile| Command::CheckPair {
        sender: Box::new(a.clone()),
        recipient: Box::new(p.clone()),
    };
    api(&db, &a, pair(&b), 409);
    api(&db, &b, pair(&c), 403);
    api(&db, &a, pair(&c), 200);
    send(&db, &a, &message(&a, &b, 1), 409);
    send(&db, &a, &message(&a, &c, 2), 200);
    api(&db, &c, Command::Unregister { profile: c.clone() }, 200);
    let replacement = Profile {
        revision: id(900),
        ..b.clone()
    };
    register(&db, &replacement);
    api(&db, &a, name(&replacement), 409);
    send(&db, &a, &message(&a, &replacement, 3), 200);
}

#[test]
fn exact_retries_cannot_retarget_revive_or_replace_an_answer() {
    let db = Memory::default();
    let (a, b, c) = (peer("alex", 1), peer("blair", 2), peer("chen", 3));
    for p in [&a, &b, &c] {
        register(&db, p);
    }
    let msg = message(&a, &b, 1);
    let accepted = send(&db, &a, &msg, 200);
    assert_eq!(send(&db, &a, &msg, 200), accepted);
    send(
        &db,
        &a,
        &Exchange {
            recipient: c,
            ..msg.clone()
        },
        409,
    );
    send(
        &db,
        &a,
        &Exchange {
            text: "revised".into(),
            ..msg.clone()
        },
        409,
    );
    send(
        &db,
        &a,
        &Exchange {
            expires_at: now() - 1,
            ..msg.clone()
        },
        410,
    );
    send(
        &db,
        &a,
        &Exchange {
            received: true,
            ..msg.clone()
        },
        400,
    );
    let answer = |v: &str| Change::Reply {
        reply: Reply {
            text: v.into(),
            outcome: "blocked".into(),
        },
    };
    let answered = change(&db, &b, &msg, answer("missing input"), 200);
    assert_eq!(
        change(&db, &b, &msg, answer("missing input"), 200),
        answered
    );
    change(&db, &b, &msg, answer("other"), 409);
    let withdrawn = change(&db, &a, &msg, Change::Cancel, 200);
    assert_eq!(withdrawn["reply"], answered["reply"]);
    assert_eq!(withdrawn["expires_at"], msg.expires_at);
    assert_eq!(send(&db, &a, &msg, 200), withdrawn);
    let second = message(&a, &b, 2);
    send(&db, &a, &second, 200);
    change(&db, &a, &second, Change::Cancel, 200);
    change(&db, &b, &second, answer("late"), 409);
    let notice = Exchange {
        kind: "tell".into(),
        ..message(&a, &b, 3)
    };
    send(&db, &a, &notice, 200);
    change(&db, &b, &notice, answer("unexpected"), 400);
}

fn inbox_cursor(p: &Profile, n: usize) -> String {
    let route = Sha256::digest(format!("{}\0{}", p.account_id, p.device_id));
    format!("team-harness/mail/v1/i/{route:x}/{}", id(300 + n))
}

#[test]
fn empty_inbox_page_requires_forward_progress_on_the_original_device() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("alex", 2));
    register(&db, &a);
    let cursor = inbox_cursor(&a, 3);
    db.empty_page(cursor.clone());
    let page = read(&db, &a, &[], None, 200);
    assert_eq!(page["items"], json!([]));
    assert_eq!(page["next_cursor"], cursor);
    for invalid in [
        inbox_cursor(&b, 4),
        format!("{cursor}x"),
        cursor.clone(),
        inbox_cursor(&a, 2),
    ] {
        db.empty_page(invalid);
        read(&db, &a, &[], Some(cursor.clone()), 503);
    }
    read(&db, &a, &[], Some(cursor), 204);
}

#[test]
fn empty_inbox_page_advances_past_only_processed_changes() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    register(&db, &a);
    register(&db, &b);
    let outgoing = [1, 2, 3, 4, 7].map(|n| message(&a, &b, n));
    for msg in &outgoing {
        send(&db, &a, msg, 200);
        change(&db, &b, msg, Change::Ack { is_reply: false }, 200);
    }
    send(&db, &b, &message(&b, &a, 6), 200);
    let known = outgoing.each_ref();
    db.empty_page(inbox_cursor(&a, 5));
    let first = read(&db, &a, &known, None, 200);
    assert_eq!(first["items"].as_array().unwrap().len(), 3);
    assert_eq!(first["next_cursor"], inbox_cursor(&a, 3));
    db.empty_page(inbox_cursor(&a, 5));
    let second = read(&db, &a, &known, Some(inbox_cursor(&a, 3)), 200);
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_eq!(second["items"][0]["request_id"], id(304));
    assert_eq!(second["next_cursor"], inbox_cursor(&a, 5));
    let last = read(&db, &a, &known, Some(inbox_cursor(&a, 5)), 200);
    assert_eq!(last["items"][0]["request_id"], id(306));
    assert_eq!(last["items"][1]["request_id"], id(307));
    assert!(last["next_cursor"].is_null());
}

#[test]
fn continuation_is_not_quiet_and_both_directions_progress() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    register(&db, &a);
    register(&db, &b);
    let mut msgs = vec![];
    for i in 0..READ_SCAN + 2 {
        let incoming = message(&b, &a, i);
        send(&db, &b, &incoming, 200);
        msgs.push(incoming);
    }
    let outgoing = message(&a, &b, READ_SCAN + 2);
    send(&db, &a, &outgoing, 200);
    change(&db, &b, &outgoing, Change::Ack { is_reply: false }, 200);
    let known: Vec<_> = msgs.iter().take(READ_SCAN).chain([&outgoing]).collect();
    let first = read(&db, &a, &known, None, 200);
    assert_eq!(first["items"], json!([]));
    let cursor = first["next_cursor"].as_str().unwrap().to_string();
    let last = read(&db, &a, &known, Some(cursor.clone()), 200);
    assert_eq!(last["items"][0]["request_id"], msgs[READ_SCAN].request_id);
    assert_eq!(last["items"][2]["received"], true);
    assert!(last["next_cursor"].is_null());
    read(&db, &b, &known, Some(cursor), 400);
    read(&db, &a, &known, Some("{}".into()), 400);
    let changes = read(&db, &a, &[], None, 200);
    assert_eq!(changes["items"].as_array().unwrap().len(), 3);
    assert!(changes["next_cursor"].is_string());
}

#[test]
fn withdrawal_after_uncertain_submission_protects_both_commit_orderings() {
    let db = Memory::default();
    let (a, b, c) = (peer("alex", 1), peer("blair", 2), peer("chen", 3));
    for p in [&a, &b, &c] {
        register(&db, p);
    }
    let cancel = |e: &Exchange| Command::WithdrawPending {
        attempt: Withdrawal {
            key: e.key(),
            device_id: e.sender.device_id.clone(),
            expires_at: e.expires_at,
            digest: format!("{:x}", Sha256::digest(serde_json::to_vec(e).unwrap())),
        },
    };
    let before = message(&a, &b, 1);
    api(&db, &b, cancel(&before), 403);
    api(&db, &c, cancel(&before), 403);
    let marker = api(&db, &a, cancel(&before), 200);
    assert_eq!(marker["withdrawn"]["key"]["request_id"], before.request_id);
    assert_eq!(api(&db, &a, cancel(&before), 200), marker);
    assert!(!marker.to_string().contains(&before.text));
    send(&db, &a, &before, 409);
    send(
        &db,
        &a,
        &Exchange {
            recipient: c,
            ..before.clone()
        },
        409,
    );
    read(&db, &b, &[], None, 204);
    let after = message(&a, &b, 2);
    send(&db, &a, &after, 200);
    let changed = Exchange {
        text: "retargeted".into(),
        ..after.clone()
    };
    api(&db, &a, cancel(&changed), 409);
    assert_eq!(
        change(&db, &b, &after, Change::Check, 200)["cancelled"],
        false
    );
    let withdrawn = api(&db, &a, cancel(&after), 200);
    assert_eq!(withdrawn["message"]["cancelled"], true);
    assert_eq!(api(&db, &a, cancel(&after), 200), withdrawn);
    assert_eq!(read(&db, &b, &[], None, 200)["items"][0]["cancelled"], true);
}

#[test]
fn invalid_profiles_and_oversized_utf8_are_rejected_before_storage() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    for profile in [
        Profile {
            name: id(1),
            ..a.clone()
        },
        Profile {
            project: "/private/checkout".into(),
            ..a.clone()
        },
        Profile {
            charter: "x".repeat(1025),
            ..a.clone()
        },
    ] {
        api(&db, &a, Command::Register { profile }, 400);
    }
    assert!(db.0.lock().unwrap().is_empty());
    register(&db, &a);
    register(&db, &b);
    let mut e = message(&a, &b, 1);
    e.text = "节".repeat(2731);
    send(&db, &a, &e, 400);
    e.text.pop();
    e.text.push_str("OK");
    send(&db, &a, &e, 200);
    let r = Reply {
        text: "x".repeat(th_mailbox::MAX_TEXT + 1),
        outcome: "answered".into(),
    };
    change(&db, &b, &e, Change::Reply { reply: r }, 400);
    assert_eq!(change(&db, &a, &e, Change::Check, 200)["version"], 1);
}

#[test]
fn request_ids_cannot_be_reused_by_another_sender_or_for_a_withdrawal() {
    let db = Memory::default();
    let (a, b, c) = (peer("alex", 1), peer("blair", 2), peer("chen", 3));
    for actor in [&a, &b, &c] {
        register(&db, actor);
    }
    let original = message(&a, &b, 1);
    let accepted = send(&db, &a, &original, 200);
    let other = message(&c, &b, 1);
    send(&db, &c, &other, 409);
    send(&db, &c, &message(&c, &a, 1), 409);
    api(
        &db,
        &c,
        Command::WithdrawPending {
            attempt: Withdrawal {
                key: other.key(),
                device_id: c.device_id.clone(),
                expires_at: other.expires_at,
                digest: format!("{:x}", Sha256::digest(serde_json::to_vec(&other).unwrap())),
            },
        },
        409,
    );
    assert_eq!(send(&db, &a, &original, 200), accepted);
    assert_eq!(read(&db, &b, &[], None, 200)["items"], json!([accepted]));
}

#[test]
fn retired_sender_changes_reach_only_the_original_known_recipient() {
    let db = Memory::default();
    let (a, b, c) = (peer("alex", 1), peer("blair", 2), peer("chen", 3));
    for p in [&a, &b, &c] {
        register(&db, p);
    }
    let msg = message(&a, &b, 1);
    send(&db, &a, &msg, 200);
    api(&db, &a, Command::Unregister { profile: a.clone() }, 200);
    read(&db, &b, &[], None, 204);
    let status = read(&db, &b, &[&msg], None, 200);
    assert_eq!(status["retired"][0]["version"], 1);
    assert!(!status.to_string().contains(&msg.text));
    let known = Exchange {
        retired: true,
        version: 1,
        ..msg.clone()
    };
    read(&db, &b, &[&known], None, 204);
    let cancelled = change(&db, &a, &msg, Change::Cancel, 200);
    assert_eq!(cancelled["cancelled"], true);
    assert!(!cancelled.to_string().contains(&msg.text));
    let status = read(&db, &b, &[&known], None, 200);
    assert_eq!(status["retired"][0]["cancelled"], true);
    assert_eq!(status["retired"][0]["version"], 2);
    read(&db, &c, &[&msg], None, 204);
    read(&db, &peer("blair", 99), &[&msg], None, 204);
    let fake = Exchange {
        text: "swapped".into(),
        ..msg.clone()
    };
    read(&db, &b, &[&fake], None, 204);
    change(&db, &b, &msg, Change::Check, 409);
}

#[test]
fn saved_reply_remains_available_to_the_active_original_sender_after_peer_retires() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    for p in [&a, &b] {
        register(&db, p);
    }
    let msg = message(&a, &b, 1);
    send(&db, &a, &msg, 200);
    let reply = Reply {
        text: "existing evidence".into(),
        outcome: "answered".into(),
    };
    change(
        &db,
        &b,
        &msg,
        Change::Reply {
            reply: reply.clone(),
        },
        200,
    );
    api(&db, &b, Command::Unregister { profile: b.clone() }, 200);
    let original = read(&db, &a, &[&msg], None, 200);
    assert_eq!(original["retired"][0]["reply"]["text"], reply.text);
    assert!(!original.to_string().contains(&msg.text));
    let wrong = Exchange {
        text: "forged input".into(),
        ..msg.clone()
    };
    read(&db, &a, &[&wrong], None, 204);
    read(&db, &peer("alex", 18), &[&msg], None, 204);
    read(&db, &b, &[], None, 204);
    let retired = read(&db, &b, &[&msg], None, 200);
    assert!(!retired.to_string().contains(&reply.text));
    assert!(!retired.to_string().contains(&msg.text));
    api(&db, &a, Command::Unregister { profile: a.clone() }, 200);
    let retired = read(&db, &a, &[&msg], None, 200);
    assert!(!retired.to_string().contains(&reply.text));
    let cancelled = change(&db, &a, &msg, Change::Cancel, 200);
    assert!(!cancelled.to_string().contains(&reply.text));
    assert!(!cancelled.to_string().contains(&msg.text));
}

#[test]
fn twelve_retained_records_are_one_idle_request_and_long_windows_keep_making_progress() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    for p in [&a, &b] {
        register(&db, p);
    }
    let mut rows = vec![];
    for n in 0..(th_mailbox::MAX_KNOWN + 5) {
        let e = if n % 2 == 0 {
            message(&a, &b, n)
        } else {
            message(&b, &a, n)
        };
        send(&db, &e.sender, &e, 200);
        rows.push(e);
        if rows.len() == 12 {
            read(&db, &a, &rows.iter().collect::<Vec<_>>(), None, 204);
        }
    }
    let first = rows.len() - 5;
    for e in &rows[first..] {
        change(&db, &e.recipient, e, Change::Ack { is_reply: false }, 200);
    }
    let mut cursor: Option<String> = None;
    let mut ids = vec![];
    let mut checks = 0;
    loop {
        let after = cursor
            .as_deref()
            .and_then(|s| s.rsplit_once('/'))
            .map_or("", |(_, id)| id);
        let window = rows
            .iter()
            .filter(|e| e.request_id.as_str() > after)
            .take(READ_SCAN + 1)
            .collect::<Vec<_>>();
        let page = read(&db, &a, &window, cursor.clone(), 200);
        let changes = page["items"].as_array().unwrap();
        assert!(changes.len() <= 3);
        ids.extend(
            changes
                .iter()
                .map(|e| e["request_id"].as_str().unwrap().to_owned()),
        );
        checks += 1;
        let Some(next) = page["next_cursor"].as_str() else {
            break;
        };
        assert!(cursor.as_deref().is_none_or(|prior| prior < next));
        cursor = Some(next.to_string());
        assert!(checks < 16);
    }
    assert!(checks > 1);
    assert_eq!(
        ids,
        rows[first..]
            .iter()
            .map(|e| e.request_id.clone())
            .collect::<Vec<_>>()
    );
}

#[test]
fn directory_only_lists_live_revisions_and_repairs_interrupted_index_writes() {
    let db = Memory::default();
    let who = peer("alex", 1);
    for number in 2..36 {
        let old = peer("alex", number);
        register(&db, &old);
        api(
            &db,
            &old,
            Command::Unregister {
                profile: old.clone(),
            },
            200,
        );
        api(
            &db,
            &old,
            Command::Register {
                profile: old.clone(),
            },
            409,
        );
    }
    register(&db, &who);
    let find = || api(&db, &who, Command::Find { cursor: None }, 200);
    let page = find();
    assert_eq!(page["items"], json!([who]));
    assert!(page["next_cursor"].is_null());
    let listing = format!("team-harness/mail/v1/p/{}/{}", who.peer_id, who.revision);
    let late = db.0.lock().unwrap().remove(&listing).unwrap();
    // A lost index insertion is repaired by the original registration retry.
    register(&db, &who);
    assert_eq!(find(), page);
    api(
        &db,
        &who,
        Command::Unregister {
            profile: who.clone(),
        },
        200,
    );
    let newer = Profile {
        revision: id(999),
        ..who.clone()
    };
    register(&db, &newer);
    // An abandoned listing cannot resurrect an old grant or retire a newer one.
    db.0.lock().unwrap().insert(listing.clone(), late);
    assert_eq!(find()["items"], json!([newer]));
    assert!(!db.0.lock().unwrap().contains_key(&listing));
    api(
        &db,
        &who,
        Command::Unregister {
            profile: who.clone(),
        },
        200,
    );
    assert_eq!(find()["items"], json!([newer]));
}

#[test]
fn a_stale_duplicate_hint_cannot_block_an_unrelated_request() {
    let db = Memory::default();
    let (a, b, c) = (peer("alex", 1), peer("blair", 2), peer("chen", 3));
    for actor in [&a, &b, &c] {
        register(&db, actor);
    }
    let original = message(&a, &b, 1);
    let duplicate = message(&c, &b, 1);
    let fresh = message(&c, &b, 2);
    send(&db, &a, &original, 200);
    send(&db, &c, &fresh, 200);
    change(&db, &a, &original, Change::Cancel, 200);
    let page = read(&db, &b, &[&duplicate, &original], None, 200);
    assert_eq!(page["items"][0]["cancelled"], true);
    assert_eq!(page["items"][1]["request_id"], fresh.request_id);
    assert!(page["next_cursor"].is_null());
}

#[test]
fn name_index_only_tracks_accepted_grants_and_recovers_from_interrupted_writes() {
    let db = Memory::default();
    let first = peer("alex", 1);
    let second = Profile {
        name: first.name.clone(),
        ..peer("blair", 2)
    };
    let name = Command::VerifyName {
        profile: first.clone(),
    };
    let enroll = Command::Register {
        profile: second.clone(),
    };
    register(&db, &first);
    db.fail_write("team-harness/mail/v1/r/");
    api(&db, &second, enroll.clone(), 409);
    api(&db, &first, name.clone(), 200);
    db.fail_write("team-harness/mail/v1/n/");
    api(&db, &second, enroll.clone(), 409);
    assert_eq!(
        api(&db, &first, Command::Find { cursor: None }, 200)["items"],
        json!([first])
    );
    api(&db, &second, enroll, 200);
    assert_eq!(
        api(&db, &first, Command::Find { cursor: None }, 200)["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    api(&db, &first, name.clone(), 409);
    api(
        &db,
        &second,
        Command::Unregister {
            profile: second.clone(),
        },
        200,
    );
    api(&db, &first, name, 409);
}

#[test]
fn interrupt_before_name_indexing_cannot_erase_a_real_retirement_or_reserve_a_fake_name() {
    let db = Memory::default();
    let first = peer("alex", 1);
    let second = Profile {
        name: first.name.clone(),
        ..peer("blair", 2)
    };
    let never = Profile {
        name: first.name.clone(),
        ..peer("chen", 3)
    };
    api(
        &db,
        &never,
        Command::Unregister {
            profile: never.clone(),
        },
        200,
    );
    register(&db, &first);
    let name = Command::VerifyName {
        profile: first.clone(),
    };
    api(&db, &first, name.clone(), 200);
    db.fail_write("team-harness/mail/v1/n/");
    api(
        &db,
        &second,
        Command::Register {
            profile: second.clone(),
        },
        409,
    );
    api(
        &db,
        &second,
        Command::Unregister {
            profile: second.clone(),
        },
        200,
    );
    api(&db, &first, name, 409);
}
