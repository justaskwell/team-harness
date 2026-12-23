//! Deliver to a pinned Codex conversation. A native receipt is not evidence of
//! a turn, and a turn is not evidence that the recipient performed a write.
mod rpc;
#[cfg(test)]
mod tests;

use crate::{Error, Result};
use rpc::Server;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

pub(super) struct Verified {
    pub cwd: PathBuf,
    pub account: String,
}

#[derive(Clone, Copy)]
pub(super) struct Delivery<'a> {
    pub thread: &'a str,
    pub cwd: &'a Path,
    pub account: &'a str,
    pub attempt: &'a str,
    pub body: &'a str,
    /// A prior submission could have happened. Never add again from absence.
    pub submitted: bool,
}

pub(super) trait Journal {
    /// Exclusive destination lock, bounded wait. The registry and request
    /// locks used by the other methods must not be held across RPC calls.
    fn lock(&self) -> Result<File>;
    fn check(&self) -> Result<()>;
    fn eligible(&self, attempt: &str, body: &str) -> bool;
    fn record(&self, stage: &str, native_id: Option<&str>, turn_id: Option<&str>) -> Result<()>;
}

fn blocked(code: &str, message: &str) -> Error {
    Error::new(4, code, message)
}

fn protocol() -> Error {
    blocked(
        "AGENT_HOST_UNSUPPORTED",
        "Use a verified macOS Codex build with experimental queue support",
    )
}

fn uncertain() -> Error {
    Error::new(
        5,
        "AGENT_OUTCOME_UNCERTAIN",
        "Check the original conversation and its effects before recovery",
    )
}

fn approval() -> Error {
    blocked(
        "AGENT_HOST_APPROVAL",
        "Resolve the pending request in the original Codex conversation",
    )
}

fn stopped() -> Error {
    blocked(
        "AGENT_HOST_STOPPED",
        "Check the interrupted turn in Codex before continuing",
    )
}

fn backlog() -> Error {
    blocked(
        "AGENT_HOST_BACKLOG",
        "Resolve unverified or paused inputs in the destination's queue",
    )
}

fn open(delivery: bool) -> Result<Server> {
    if !(cfg!(target_os = "macos")
        || cfg!(debug_assertions) && std::env::var_os("TH_TEST_CODEX_DIR").is_some())
    {
        return Err(protocol());
    }
    let mut command = Command::new("codex");
    if let Some(home) = std::env::var_os("HOME") {
        command.current_dir(home);
    }
    let stop = Arc::new(AtomicBool::new(false));
    // The private delivery worker handles just one attempt and exits.
    if delivery {
        for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
            signal_hook::flag::register(sig, stop.clone())?;
        }
    }
    let (seconds, cleanup) = if delivery { (117, 3) } else { (4, 1) };
    Server::open(
        &mut command,
        Duration::from_secs(seconds),
        Duration::from_secs(cleanup),
        stop,
    )
}

pub(super) fn verify(thread: &str) -> Result<Verified> {
    inspect(&mut open(false)?, thread).map(|(verified, _)| verified)
}

/// Only a currently active message from the pinned attempt can establish
/// automatic authority. A pasted message or a historic match is insufficient.
pub(super) fn current(
    thread: &str,
    cwd: &Path,
    account: &str,
    attempt: &str,
    body: &str,
) -> Result<bool> {
    let mut server = open(false)?;
    let (verified, info) = inspect(&mut server, thread)?;
    if verified.cwd != cwd || verified.account != account {
        return Ok(false);
    }
    let turns = history(&mut server, thread, None)?;
    Ok(server.pending.is_none() && is_current(&info, &turns, attempt, body))
}

fn is_current(info: &Value, turns: &[Value], attempt: &str, body: &str) -> bool {
    // A separate reader can see an executing turn as notLoaded with an
    // interrupted snapshot and no end time. An actual stop, idle owner,
    // waiting approval or missing activity flags cannot establish authority.
    if info["status"]["type"] == "idle" || !matches!(busy(info, turns), Ok(true)) {
        return false;
    }
    turns.first().is_some_and(|turn| {
        ongoing(turn)
            && turn["items"]
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .rev()
                        .find(|item| item["type"] == "userMessage")
                })
                .is_some_and(|item| {
                    item["clientId"] == attempt && text(&item["content"]) == Some(body)
                })
    })
}

fn inspect(server: &mut Server, thread: &str) -> Result<(Verified, Value)> {
    let mut live = false;
    for archived in [false, true] {
        let page = server.call(
            "thread/list",
            json!({
                "includedThreadIds":[thread],"currentAccountOnly":true,"archived":archived
            }),
        )?;
        let data = page["data"].as_array().ok_or_else(protocol)?;
        if page.get("nextCursor") != Some(&Value::Null)
            || data.len() > 1
            || data.iter().any(|row| row["id"] != thread)
        {
            return Err(protocol());
        }
        if !data.is_empty() {
            if archived {
                return Err(blocked(
                    "AGENT_HOST_ARCHIVED",
                    "Archived conversations cannot be woken",
                ));
            }
            live = true;
        }
    }
    if !live {
        return Err(blocked(
            "AGENT_HOST_NOT_FOUND",
            "Check that the original conversation is available to this account",
        ));
    }
    let account = server.call("account/read", json!({"refreshToken":false}))?;
    let Some(user) = account["userId"]
        .as_str()
        .filter(|v| !v.is_empty() && account["account"]["type"] == "chatgpt")
    else {
        return Err(Error::new(
            3,
            "AGENT_HOST_LOGIN_REQUIRED",
            "Sign in to Codex in the original account",
        ));
    };
    let identity = json!([
        user,
        account["workspaceRouting"]["chatgptAccountId"],
        account["workspaceRouting"]["backendOrigin"]
    ]);
    let account = format!("{:x}", Sha256::digest(identity.to_string().as_bytes()));
    let mut result = server.call(
        "thread/read",
        json!({"threadId":thread,"includeTurns":false}),
    )?;
    let info = result["thread"].take();
    if info["id"] != thread || info["ephemeral"] == true {
        return Err(protocol());
    }
    let cwd = canonical_cwd(&info)?;
    Ok((Verified { cwd, account }, info))
}

fn canonical_cwd(info: &Value) -> Result<PathBuf> {
    let path = Path::new(info["cwd"].as_str().ok_or_else(protocol)?);
    if !path.is_absolute() || !path.is_dir() {
        return Err(blocked(
            "AGENT_HOST_PROJECT",
            "Restore access to the registered project",
        ));
    }
    path.canonicalize().map_err(|_| {
        blocked(
            "AGENT_HOST_PROJECT",
            "Check the registered project directory",
        )
    })
}

fn text(input: &Value) -> Option<&str> {
    let [item] = input.as_array()?.as_slice() else {
        return None;
    };
    if item["type"] != "text" || !item["text_elements"].as_array().is_some_and(Vec::is_empty) {
        return None;
    }
    item["text"].as_str()
}

fn ongoing(turn: &Value) -> bool {
    turn["status"] == "inProgress"
        || (turn["status"] == "interrupted" && turn.get("completedAt") == Some(&Value::Null))
}

fn find_turn<'a>(turns: &'a [Value], d: &Delivery<'_>) -> Result<Option<&'a Value>> {
    let mut matched = None;
    for turn in turns {
        let items = turn["items"].as_array().ok_or_else(protocol)?;
        for item in items {
            if item["type"] == "userMessage" && item["clientId"] == d.attempt {
                if text(&item["content"]) != Some(d.body) || matched.is_some() {
                    return Err(uncertain());
                }
                matched = Some(turn);
            }
        }
    }
    Ok(matched)
}

fn next(page: &Value) -> Result<Option<&str>> {
    match page.get("nextCursor") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s)),
        _ => Err(protocol()),
    }
}

// Newest first. Hydrate only recent pages unless reconciling a prior submission.
// Stale or missing history is never authority to submit again.
fn history(server: &mut Server, thread: &str, search: Option<&Delivery<'_>>) -> Result<Vec<Value>> {
    let mut cursor = None;
    for _ in 0..16 {
        let mut page = server.call("thread/turns/list", json!({
            "threadId":thread,"sortDirection":"desc","itemsView":"full","limit":4,"cursor":cursor
        }))?;
        cursor = next(&page)?.map(str::to_owned);
        let data = page["data"].as_array_mut().ok_or_else(protocol)?;
        if data
            .iter()
            .any(|v| !v["id"].is_string() || v["itemsView"] != "full")
        {
            return Err(protocol());
        }
        if let Some(d) = search
            && cursor.is_some()
            && find_turn(data, d)?.is_none()
        {
            continue;
        }
        return Ok(std::mem::take(data));
    }
    Err(uncertain())
}

enum Queue {
    Empty,
    Other,
    Found(String),
}

fn queue(server: &mut Server, d: &Delivery<'_>, journal: &impl Journal) -> Result<Queue> {
    let mut cursor = None;
    let mut attempts = HashSet::new();
    let mut found = None;
    for _ in 0..32 {
        let page = server.call(
            "thread/queue/list",
            json!({"threadId":d.thread,"limit":32,"cursor":cursor}),
        )?;
        for item in page["data"].as_array().ok_or_else(protocol)? {
            let attempt = item["clientUserMessageId"].as_str().ok_or_else(backlog)?;
            let body = text(&item["input"]).ok_or_else(backlog)?;
            let id = item["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(backlog)?;
            if !attempts.insert(attempt.to_owned()) {
                return Err(backlog());
            }
            if attempt == d.attempt && body == d.body {
                found = Some(id.to_owned());
            } else if attempt == d.attempt || !journal.eligible(attempt, body) {
                return Err(backlog());
            }
        }
        cursor = next(&page)?.map(str::to_owned);
        if cursor.is_none() {
            return Ok(match found {
                Some(id) => Queue::Found(id),
                None if attempts.is_empty() => Queue::Empty,
                None => Queue::Other,
            });
        }
    }
    Err(backlog())
}

fn record_turn(journal: &impl Journal, turn: &Value) -> Result<bool> {
    let id = turn["id"].as_str().ok_or_else(protocol)?;
    if turn["status"] == "interrupted" && ongoing(turn) {
        return Err(uncertain());
    }
    if ongoing(turn) {
        journal.record("running", None, Some(id))?;
        return Ok(false);
    }
    match turn["status"].as_str() {
        Some("completed") => journal.record("completed", None, Some(id))?,
        Some("interrupted") => {
            journal.record("stopped", None, Some(id))?;
            return Err(stopped());
        }
        _ => return Err(uncertain()),
    }
    Ok(true)
}

fn context(server: &mut Server, d: &Delivery<'_>) -> Result<Value> {
    let (verified, metadata) = inspect(server, d.thread)?;
    if verified.cwd != d.cwd || verified.account != d.account {
        return Err(blocked(
            "AGENT_HOST_MISMATCH",
            "Restore the original Codex account and project",
        ));
    }
    Ok(metadata)
}

fn busy(info: &Value, turns: &[Value]) -> Result<bool> {
    let active = match info["status"]["type"].as_str() {
        Some("active") => {
            let flags = info["status"]["activeFlags"]
                .as_array()
                .ok_or_else(protocol)?;
            if !flags.is_empty() {
                return Err(approval());
            }
            true
        }
        Some("idle" | "notLoaded") => false,
        _ => return Err(protocol()),
    };
    if let Some(turn) = turns.first() {
        if ongoing(turn) {
            return Ok(true);
        }
        if turn["status"] != "completed" {
            return Err(stopped());
        }
    }
    Ok(active)
}

fn submit(server: &mut Server, d: &Delivery<'_>, journal: &impl Journal) -> Result<String> {
    if server.pending.is_some() {
        return Err(approval());
    }
    journal.check()?;
    journal.record("submitting", None, None)?;
    journal.check()?;
    let result = server.call(
        "thread/queue/add",
        json!({
            "threadId":d.thread, "clientUserMessageId":d.attempt,
            "input":[{"type":"text","text":d.body,"text_elements":[]}]
        }),
    )?;
    let item = &result["queuedSubmission"];
    if item["clientUserMessageId"] != d.attempt || text(&item["input"]) != Some(d.body) {
        return Err(uncertain());
    }
    item["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(uncertain)
}

fn reconcile(server: &mut Server, d: &Delivery<'_>, journal: &impl Journal) -> Result<()> {
    let turns = history(server, d.thread, Some(d))?;
    record_turn(journal, find_turn(&turns, d)?.ok_or_else(uncertain)?)?;
    Ok(())
}

fn admit(
    server: &mut Server,
    d: &Delivery<'_>,
    journal: &impl Journal,
) -> Result<Option<Vec<String>>> {
    journal.check()?;
    let info = context(server, d)?;
    let turns = history(server, d.thread, None)?;
    let pending = queue(server, d, journal)?;
    if let Some(turn) = find_turn(&turns, d)? {
        if !d.submitted || matches!(pending, Queue::Found(_)) {
            return Err(uncertain());
        }
        record_turn(journal, turn)?;
        return Ok(None);
    }
    if d.submitted && !matches!(pending, Queue::Found(_)) {
        reconcile(server, d, journal)?;
        return Ok(None);
    }
    let owner_may_be_active = busy(&info, &turns)?;
    if !d.submitted && matches!(pending, Queue::Found(_)) {
        return Err(uncertain());
    }
    let native = match pending {
        Queue::Found(id) => id,
        _ => submit(server, d, journal)?,
    };
    journal.record("queued", Some(&native), None)?;
    if owner_may_be_active {
        // A persisted interruption with no end time can be a live turn.
        return Ok(None);
    }
    let info = context(server, d)?;
    let turns = history(server, d.thread, None)?;
    if let Some(turn) = find_turn(&turns, d)? {
        record_turn(journal, turn)?;
        return Ok(None);
    }
    if busy(&info, &turns)? {
        return Ok(None);
    }
    match queue(server, d, journal)? {
        Queue::Found(id) if id == native => {}
        Queue::Found(_) => return Err(uncertain()),
        _ => {
            reconcile(server, d, journal)?;
            return Ok(None);
        }
    }
    if server.pending.is_some() {
        return Err(approval());
    }
    journal.check()?;
    // A resume may release the entire queue. No cwd, tool, sandbox, reviewer
    // or permission override is inherited from the sender.
    match server.call("thread/resume", json!({"threadId":d.thread})) {
        Err(e) if e.code == "AGENT_HOST_ACTIVE_WRITER" => Ok(None),
        Err(e) => Err(e),
        Ok(resumed) => {
            let thread = &resumed["thread"];
            if thread["id"] != d.thread || canonical_cwd(thread)? != d.cwd {
                return Err(uncertain());
            }
            // A resumed server may replay earlier events. Never treat an
            // already observed turn ID as a new receipt or an owned prompt.
            let prior = turns
                .iter()
                .filter_map(|turn| turn["id"].as_str().map(str::to_owned))
                .collect();
            Ok(Some(prior))
        }
    }
}

fn follow(
    server: &mut Server,
    d: &Delivery<'_>,
    journal: &impl Journal,
    guard: &mut Option<File>,
    prior: &[String],
) -> Result<()> {
    let mut completed = false;
    let mut tracked = None;
    loop {
        if Instant::now() >= server.deadline {
            return Err(uncertain());
        }
        let info = server.call(
            "thread/read",
            json!({"threadId":d.thread,"includeTurns":false}),
        )?;
        if info["thread"]["id"] != d.thread || canonical_cwd(&info["thread"])? != d.cwd {
            return Err(uncertain());
        }
        let turns = history(server, d.thread, None)?;
        let matched = find_turn(&turns, d)?;
        if matched.is_some_and(|turn| prior.iter().any(|id| turn["id"] == *id)) {
            return Err(uncertain());
        }
        if let Some((thread_id, turn_id)) = server.pending.as_ref() {
            if thread_id == d.thread && matched.is_some_and(|t| t["id"] == *turn_id && ongoing(t)) {
                journal.record("pending_approval", None, Some(turn_id))?;
                // Never grant or decline. Interrupt only our own blocked turn.
                let _ = server.call(
                    "turn/interrupt",
                    json!({"threadId":d.thread,"turnId":turn_id}),
                );
            }
            return Err(approval());
        }
        if let Some(turn) = matched {
            let id = turn["id"].as_str().ok_or_else(protocol)?;
            if tracked
                .as_deref()
                .is_some_and(|matched_id| id != matched_id)
            {
                return Err(uncertain());
            }
            if !completed && (tracked.is_none() || !ongoing(turn)) {
                completed = record_turn(journal, turn)?;
                tracked = Some(id.to_owned());
            }
        }
        if completed {
            // An incoming sender may enqueue while this owner is working.
            // Acquire the destination lock and recheck before reaping our
            // server. It remains locked throughout close and wait.
            *guard = Some(journal.lock()?);
            let empty = matches!(queue(server, d, journal)?, Queue::Empty);
            let status = server.call(
                "thread/read",
                json!({"threadId":d.thread,"includeTurns":false}),
            )?;
            if empty && status["thread"]["status"]["type"] == "idle" && server.pending.is_none() {
                return Ok(());
            }
            guard.take();
        }
        server.wait_for_turn(d.thread)?;
    }
}

fn dispatch(server: &mut Server, d: &Delivery<'_>, journal: &impl Journal) -> Result<()> {
    let mut guard = Some(journal.lock()?);
    // Limit the admission lock even if several pages or RPCs stall.
    let deadline = server.deadline;
    server.deadline = deadline.min(Instant::now() + Duration::from_secs(5));
    let admission = admit(server, d, journal);
    server.deadline = deadline;
    let result = match admission {
        Ok(Some(prior)) => {
            guard.take();
            follow(server, d, journal, &mut guard, &prior)
        }
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    if guard.is_none() {
        guard = journal.lock().ok();
    }
    let closed = server.close();
    if !closed || guard.is_none() {
        let mut error = result.err().unwrap_or_else(uncertain);
        error.data = json!({"shutdown_uncertain":true});
        return Err(error);
    }
    result
}

pub(super) fn deliver(d: Delivery<'_>, journal: &impl Journal) -> Result<()> {
    dispatch(&mut open(true)?, &d, journal)
}
