//! Inspect one saved review through a private reader. Neither a completed
//! review nor an unloaded reader establishes control of a Desktop session.
use super::{Authority, History, Request, Server};
use crate::{Error, Result, agent::host};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{os::unix::fs::MetadataExt, path::Path};

fn unverified() -> Error {
    Error::new(
        4,
        "JOB_SESSION_UNVERIFIED",
        "Check the original Codex account, review directory and completed session. No control was transferred.",
    )
}

// A different job can have the same layout. Bind the actual path and
// directory identities at admission, before the provider sees any text.
pub(super) fn directory_pin(jobs: &Path, cwd: &Path) -> Result<[u8; 32]> {
    let base = cwd.parent().ok_or_else(unverified)?;
    if base.parent() != Some(jobs)
        || base
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("check-"))
            .is_none_or(str::is_empty)
        || cwd.file_name().is_none_or(|name| name != "work")
    {
        return Err(unverified());
    }
    let mut digest = Sha256::new().chain_update(cwd.as_os_str().as_encoded_bytes());
    for dir in [base, cwd] {
        crate::workspace::directory(dir, false).map_err(|_| unverified())?;
        let meta = dir.symlink_metadata().map_err(|_| unverified())?;
        if !meta.is_dir() {
            return Err(unverified());
        }
        digest.update(meta.dev().to_le_bytes());
        digest.update(meta.ino().to_le_bytes());
    }
    Ok(digest.finalize().into())
}

fn state<'a>(info: &'a Value, cwd: &Path) -> Result<&'a str> {
    if info["ephemeral"] != false
        || !info["forkedFromId"].is_null()
        || info["modelProvider"] != "openai"
        || info["cwd"].as_str() != cwd.to_str()
    {
        return Err(unverified());
    }
    info["status"]["type"]
        .as_str()
        .filter(|s| matches!(*s, "idle" | "notLoaded"))
        .ok_or_else(unverified)
}

fn completed<'a>(page: &'a Value, view: &str) -> Result<&'a Value> {
    let [turn] = page["data"].as_array().ok_or_else(unverified)?.as_slice() else {
        return Err(unverified());
    };
    let end = turn["completedAt"]
        .as_u64()
        .filter(|s| *s > 0 && *s <= chrono::Utc::now().timestamp().cast_unsigned())
        .ok_or_else(unverified)?;
    if turn["itemsView"] != view
        || turn["status"] != "completed"
        || (!turn["startedAt"].is_null()
            && turn["startedAt"].as_u64().is_none_or(|start| start > end))
        || !turn["error"].is_null()
        || turn["id"].as_str().is_none_or(str::is_empty)
    {
        return Err(unverified());
    }
    Ok(turn)
}

fn matches_review(turn: &Value, input: &Value, result: &str) -> Result<()> {
    let mut accepted = false;
    let mut answered = false;
    for item in turn["items"].as_array().ok_or_else(unverified)? {
        match item["type"].as_str() {
            Some("userMessage") if !accepted && item["content"] == *input => accepted = true,
            Some("reasoning") => (),
            Some("agentMessage") if accepted && !answered && item["phase"] == "commentary" => (),
            Some("agentMessage")
                if accepted
                    && !answered
                    && (item["phase"] == "final_answer" || item["phase"].is_null())
                    && item["text"] == result =>
            {
                answered = true;
            }
            _ => return Err(unverified()),
        }
    }
    if !answered {
        return Err(unverified());
    }
    Ok(())
}

fn inspect(
    server: &mut Server,
    jobs: &Path,
    directory: &[u8; 32],
    session: &str,
    account: &str,
    input: &Value,
    result: &str,
) -> Result<Value> {
    if host::read_account(server)? != account || server.pending.is_some() {
        return Err(unverified());
    }
    let (binding, info) = host::inspect(server, session)?;
    if binding.account != account || server.pending.is_some() {
        return Err(unverified());
    }
    if &directory_pin(jobs, &binding.cwd)? != directory {
        return Err(unverified());
    }
    state(&info, &binding.cwd)?;
    let first = server.call(
        "thread/turns/list",
        json!({
            "threadId":session,"sortDirection":"asc","limit":1,"itemsView":"full"
        }),
    )?;
    let review = completed(&first, "full")?;
    matches_review(review, input, result)?;

    // A separate reader can report notLoaded while another client has a
    // running turn. Inspect only the last header, never later message bodies.
    let last = server.call(
        "thread/turns/list",
        json!({
            "threadId":session,"sortDirection":"desc","limit":1,"itemsView":"notLoaded"
        }),
    )?;
    let latest = completed(&last, "notLoaded")?;
    let same_turn = review["id"] == latest["id"];
    if host::next(&first)?.is_none() != same_turn
        || same_turn && review["completedAt"] != latest["completedAt"]
        || latest["completedAt"].as_u64() < review["completedAt"].as_u64()
    {
        return Err(unverified());
    }
    let queue = server.call("thread/queue/list", json!({"threadId":session,"limit":1}))?;
    if !queue["data"].as_array().is_some_and(Vec::is_empty) || host::next(&queue)?.is_some() {
        return Err(unverified());
    }
    let info = host::metadata(server, session)?;
    let status = state(&info, &binding.cwd)?;
    if host::read_account(server)? != account
        || server.pending.is_some()
        || &directory_pin(jobs, &binding.cwd)? != directory
    {
        return Err(unverified());
    }
    // Use the accepted review's provider time, even after a continuation.
    // The local save time and verification time cannot date that event.
    Ok(json!({
        "review_completed_at": review["completedAt"],
        "session_verified":true, "status":status, "idle":(status=="idle").then_some(true),
        "opened":false, "control_transferred":false
    }))
}

pub(crate) fn verify(
    req: &Request,
    authority: &Authority,
    session: &str,
    directory: Option<&[u8; 32]>,
    result: &str,
) -> Result<Value> {
    let directory = directory.ok_or_else(unverified)?;
    if req.history != History::Native
        || req.provider != "codex"
        || !th_mailbox::valid_id(session)
        || result.trim().is_empty()
    {
        return Err(unverified());
    }
    // A read requires the original executable, profile and identity, but
    // never a new turn, execution grant or rate-limit check.
    let jobs = crate::daemon::private_dir("jobs", false)?.canonicalize()?;
    let (mut server, base, _, _) = super::open_runtime(req, Some(authority))?;
    if server.runtime != authority.runtime
        || super::settings(&mut server, &base.path().join("work"))? != authority.model
    {
        return Err(unverified());
    }
    let evidence = inspect(
        &mut server,
        &jobs,
        directory,
        session,
        &authority.account,
        &super::review_input(req),
        result,
    );
    if !server.close() {
        return Err(unverified());
    }
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, process::Command, sync::Arc, time::Duration};

    #[test]
    fn reject_a_similar_directory_and_redirected_work() {
        let root = tempfile::tempdir().unwrap();
        let jobs = root.path();
        let base = jobs.join("check-a");
        let work = base.join("work");
        crate::workspace::directory(&base, true).unwrap();
        crate::workspace::directory(&work, true).unwrap();
        let original = directory_pin(jobs, &work).unwrap();
        assert!(directory_pin(&jobs.join("other"), &work).is_err());
        assert!(directory_pin(jobs, &base.join("missing")).is_err());
        let alias = jobs.join("check-b");
        symlink(&base, &alias).unwrap();
        assert!(directory_pin(jobs, &alias.join("work")).is_err());
        let moved = jobs.join("check-c");
        std::fs::rename(&base, &moved).unwrap();
        assert_ne!(directory_pin(jobs, &moved.join("work")).unwrap(), original);
    }

    #[test]
    fn match_the_single_review_and_discard_incomplete_or_unexpected_items() {
        let input = json!([{"type":"text","text":"zero","text_elements":[]}]);
        let exact = json!({"items":[
            {"type":"userMessage","content":input},
            {"type":"reasoning"},
            {"type":"agentMessage","phase":"commentary","text":"draft"},
            {"type":"agentMessage","text":"final"}
        ]});
        matches_review(&exact, &input, "final").unwrap();
        assert!(matches_review(&exact, &input, "draft").is_err());
        assert!(matches_review(&exact, &json!([]), "final").is_err());
        for row in [
            exact["items"][0].clone(),
            exact["items"][3].clone(),
            json!({"type":"fileChange"}),
        ] {
            let mut changed = exact.clone();
            changed["items"].as_array_mut().unwrap().push(row);
            assert!(matches_review(&changed, &input, "final").is_err());
        }
        let mut incomplete = exact;
        incomplete["items"].as_array_mut().unwrap().pop();
        assert!(matches_review(&incomplete, &input, "draft").is_err());
    }

    // This reader implements only account, visibility and history RPCs.
    // Starting, resuming, checking quota or asking for later text fails it.
    fn replay(case: &str) -> Result<Value> {
        let temp = tempfile::tempdir().unwrap();
        let jobs = temp.path().canonicalize().unwrap();
        let root = jobs.join("check-a");
        let cwd = root.join("work");
        crate::workspace::directory(&root, true).unwrap();
        crate::workspace::directory(&cwd, true).unwrap();
        let account = json!({"account":{"type":"chatgpt"},"userId":"one",
            "workspaceRouting":{"chatgptAccountId":"team","backendOrigin":"https://chatgpt.com"}});
        let key = host::account_key(&account)?;
        let script = r#"
import json, os, sys
case = sys.argv[1]
account = json.loads(sys.argv[2])
observed = False
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req: continue
    op = req["method"]
    p = req.get("params", {})
    if op == "initialize":
        data = dict(userAgent="th/0.180.0-alpha.5.1 test", platformFamily="unix", platformOs="macos")
    elif op == "account/read":
        assert not p["refreshToken"]
        if case == "drift" and observed: account["userId"] = "other"
        data = account
    elif op == "thread/list":
        assert p["currentAccountOnly"] and p["includedThreadIds"] == ["original"]
        data = dict(data=[] if p["archived"] else [dict(id="original")], nextCursor=None)
    else:
        assert p["threadId"] == "original"
        if op == "thread/read":
            assert not p["includeTurns"]
            status = "active" if case == "busy" and observed else "idle" if case == "idle" else "notLoaded"
            thread = dict(id="original", cwd=os.getcwd(), ephemeral=False, status=dict(type=status), modelProvider="openai")
            if case == "fork": thread["forkedFromId"] = "source"
            if case == "wrong": thread["id"] = "other"
            data = dict(thread=thread)
        elif op == "thread/turns/list":
            assert p["limit"] == 1
            first = p["sortDirection"] == "asc"
            view = "full" if first else "notLoaded"
            assert p["itemsView"] == view
            items = [dict(type="userMessage", content=["input"]), dict(type="agentMessage", phase="final_answer", text="result")] if first else []
            turn = dict(id="a" if first else "b", items=items, status="completed", itemsView=view, completedAt=42 if first else 87)
            if case=="reversed" and first: turn["startedAt"]=43
            if case=="future" and not first: turn["completedAt"]=4_102_444_800
            if case=="milliseconds" and first: turn["completedAt"]=1_798_820_327_000
            if case=="reversed-history" and not first: turn["completedAt"]=41
            if case=="changed-time" and not first: turn["id"]="a"
            if case == "unfinished" and not first:
                turn.update(status="interrupted", completedAt=None)
            data = dict(data=[turn], nextCursor=None if case=="changed-time" else "more")
            observed = True
        elif op == "thread/queue/list":
            data = dict(data=[{}] if case=="queued" else [], nextCursor=None)
        else: raise AssertionError(op)
    print(json.dumps(dict(id=req["id"],result=data)),flush=True)
"#;
        let mut cmd = Command::new("python3");
        cmd.current_dir(&cwd)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .args(["-IB", "-c", script, case, &account.to_string()]);
        let mut server = Server::open(
            &mut cmd,
            Duration::from_secs(5),
            Duration::from_secs(1),
            Arc::default(),
            true,
        )?;
        inspect(
            &mut server,
            &jobs,
            &directory_pin(&jobs, &cwd)?,
            "original",
            &key,
            &json!(["input"]),
            "result",
        )
    }

    #[test]
    fn verify_without_waking_or_claiming_control() {
        for (case, idle) in [("notLoaded", Value::Null), ("idle", json!(true))] {
            assert_eq!(
                replay(case).unwrap(),
                json!({
                    "session_verified":true,"review_completed_at":42,"idle":idle,"status":case,"opened":false,"control_transferred":false
                })
            );
        }
        for case in [
            "busy",
            "queued",
            "unfinished",
            "fork",
            "wrong",
            "drift",
            "reversed",
            "changed-time",
            "reversed-history",
            "future",
            "milliseconds",
        ] {
            assert!(replay(case).is_err(), "{case}");
        }
    }
}
