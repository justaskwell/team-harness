//! Deliver to a pinned Codex conversation. A native receipt is not evidence of
//! a turn, and a turn is not evidence that the recipient performed a write.
mod desktop;
pub(crate) mod managed;
mod origin;
mod rpc;
#[cfg(test)]
mod tests;

use crate::{Error, Result};
pub(super) use desktop::{verify_desktop, verify_desktop_destination};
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

pub(super) const STALL: Duration = Duration::from_mins(30);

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
    fn heartbeat(&self) -> Result<()> {
        Ok(())
    }
    fn snapshot(&self, turn: &str, _digest: [u8; 32]) -> Result<()> {
        self.record("running", None, Some(turn))
    }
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

fn codex_command() -> Result<Command> {
    use rustix::fs::{Access, access};
    use std::env;

    let home = crate::workspace::home()?;
    // Desktop tools may omit the user's bin directory even when the service
    // has it. Resolve just this executable, without changing the child's PATH.
    let path = env::var_os("PATH").unwrap_or_default();
    let program = env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .chain([home.join(".local/bin")])
        .map(|dir| dir.join("codex"))
        .find(|file| file.is_file() && access(file, Access::EXEC_OK).is_ok())
        .ok_or_else(|| {
            blocked(
                "AGENT_HOST_UNAVAILABLE",
                "Check for an executable codex on PATH or at $HOME/.local/bin/codex",
            )
        })?;
    let mut command = Command::new(program);
    command.current_dir(home);
    Ok(command)
}

fn open(delivery: bool) -> Result<Server> {
    open_with(delivery, codex_command)
}

fn open_with(delivery: bool, command: impl FnOnce() -> Result<Command>) -> Result<Server> {
    if !(cfg!(target_os = "macos")
        || cfg!(debug_assertions) && std::env::var_os("TH_TEST_CODEX_DIR").is_some())
    {
        return Err(protocol());
    }
    if !delivery {
        rpc::check_host_access()?;
    }
    let mut command = command()?;
    let stop = Arc::new(AtomicBool::new(false));
    // The private delivery worker handles just one attempt and exits.
    if delivery {
        for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
            signal_hook::flag::register(sig, stop.clone())?;
        }
    }
    // Account verification may contact the provider even without a token
    // refresh. Keep its budget outside the shorter delivery admission lock.
    let (seconds, cleanup) = if delivery { (117, 3) } else { (16, 1) };
    Server::open(
        &mut command,
        Duration::from_secs(seconds),
        Duration::from_secs(cleanup),
        stop,
        !delivery,
    )
}

pub(super) fn verify(thread: &str) -> Result<Verified> {
    inspect(&mut open(false)?, thread).map(|(verified, _)| verified)
}

/// A foreground operation reads the account and the matching native input
/// through one short-lived server. Nothing is cached between commands.
pub(super) struct Reader {
    server: Server,
    info: Value,
}

impl Reader {
    pub fn open(thread: &str) -> Result<(Verified, Self)> {
        let mut server = open(false)?;
        let (verified, info) = inspect(&mut server, thread)?;
        Ok((verified, Self { server, info }))
    }

    pub fn current(
        &mut self,
        attempt: &str,
        body: &str,
        pinned_turn: Option<&str>,
    ) -> Result<Option<String>> {
        let thread = self.info["id"].as_str().ok_or_else(protocol)?;
        let (turns, _) = history(&mut self.server, thread, None)?;
        if self.server.pending.is_some() || !is_current(&self.info, &turns, attempt, body) {
            return Ok(None);
        }
        verified_turn(&turns[0], pinned_turn)
    }

    pub fn can_reply(
        &mut self,
        delivery: &Delivery<'_>,
        pinned_turn: Option<&str>,
    ) -> Result<Option<String>> {
        if self.info["id"] != delivery.thread {
            return Err(protocol());
        }
        reply_evidence(&mut self.server, &self.info, delivery, pinned_turn)
    }
}

fn reply_evidence(
    server: &mut Server,
    info: &Value,
    d: &Delivery<'_>,
    pinned_turn: Option<&str>,
) -> Result<Option<String>> {
    let (turns, newest) = history(server, d.thread, Some(d))?;
    let Some(turn) = find_turn(&turns, d)? else {
        return Ok(None);
    };
    // A match on an older page can prove completion, never live authority.
    if server.pending.is_none()
        && (turn["status"] == "completed" || newest && is_current(info, &turns, d.attempt, d.body))
    {
        return verified_turn(turn, pinned_turn);
    }
    Ok(None)
}

fn verified_turn(turn: &Value, pinned: Option<&str>) -> Result<Option<String>> {
    let id = turn["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(protocol)?;
    Ok(pinned.is_none_or(|old| old == id).then(|| id.to_owned()))
}

fn is_current(info: &Value, turns: &[Value], attempt: &str, body: &str) -> bool {
    // A separate reader can see an executing turn as notLoaded with an
    // interrupted snapshot and no end time. An actual stop, idle owner,
    // waiting approval or missing activity flags cannot establish authority.
    if info["status"]["type"] == "idle" || !matches!(busy(info, turns), Ok(true)) {
        return false;
    }
    // A user steer adds an input to this same turn. Only the newest
    // turn may confer authority, and its original input must be unique.
    turns.first().is_some_and(|turn| {
        ongoing(turn)
            && turn["items"].as_array().is_some_and(|items| {
                let mut native = items
                    .iter()
                    .filter(|item| item["type"] == "userMessage" && item["clientId"] == attempt);
                native
                    .next()
                    .is_some_and(|item| text(&item["content"]) == Some(body))
                    && native.next().is_none()
            })
    })
}

fn visible(server: &mut Server, thread: &str) -> Result<()> {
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
    Ok(())
}

fn identity(server: &mut Server, thread: &str) -> Result<String> {
    visible(server, thread)?;
    read_account(server)
}

/// Pin the destination account while preparing an attended invitation.
/// Account access alone does not establish a conversation.
pub(super) fn desktop_account() -> Result<String> {
    let mut server = open(false)?;
    let key = read_account(&mut server)?;
    if server.pending.is_some() {
        return Err(approval());
    }
    Ok(key)
}

fn read_account(server: &mut Server) -> Result<String> {
    // Both transient conditions share one retry and the original deadline.
    let read =
        |s: &mut Server| account_key(&s.call("account/read", json!({"refreshToken":false}))?);
    let key = match read(server) {
        Err(e)
            if e.code == "AGENT_HOST_ROUTING_UNAVAILABLE"
                || e.code == "AGENT_HOST_RPC_FAILED" && e.data["rpc_code"] == -32603 =>
        {
            read(server)?
        }
        result => result?,
    };
    server.account = Some(key.clone());
    Ok(key)
}

fn account_key(account: &Value) -> Result<String> {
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
    let route = &account["workspaceRouting"];
    if ["chatgptAccountId", "backendOrigin"]
        .iter()
        .any(|field| route[field].as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return Err(blocked(
            "AGENT_HOST_ROUTING_UNAVAILABLE",
            "Check the Codex workspace connection and verify the original conversation again",
        ));
    }
    let identity = json!([user, route["chatgptAccountId"], route["backendOrigin"]]);
    Ok(format!(
        "{:x}",
        Sha256::digest(identity.to_string().as_bytes())
    ))
}

fn inspect(server: &mut Server, thread: &str) -> Result<(Verified, Value)> {
    let account = identity(server, thread)?;
    let info = metadata(server, thread)?;
    let cwd = canonical_cwd(&info)?;
    Ok((Verified { cwd, account }, info))
}

fn metadata(server: &mut Server, thread: &str) -> Result<Value> {
    let mut result = server.call(
        "thread/read",
        json!({"threadId":thread,"includeTurns":false}),
    )?;
    let info = result["thread"].take();
    if info["id"] != thread || info["ephemeral"] == true {
        return Err(protocol());
    }
    Ok(info)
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

// Return the matching page and whether it includes the newest turn.
// Older pages can establish completion, never ongoing authority.
fn history(
    server: &mut Server,
    thread: &str,
    search: Option<&Delivery<'_>>,
) -> Result<(Vec<Value>, bool)> {
    history_until(server, thread, search, &[])
}

fn history_until(
    server: &mut Server,
    thread: &str,
    search: Option<&Delivery<'_>>,
    prior: &[String],
) -> Result<(Vec<Value>, bool)> {
    let mut cursor = None;
    for page_index in 0..16 {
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
            && !data
                .iter()
                .any(|turn| prior.iter().any(|id| turn["id"] == *id))
        {
            continue;
        }
        return Ok((std::mem::take(data), page_index == 0));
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

// A different server may see the exact live turn as interrupted with
// no completion time. Observe that newest snapshot again without waking it.
fn observe(journal: &impl Journal, info: &Value, turns: &[Value], turn: &Value) -> Result<()> {
    if turn["status"] == "interrupted"
        && ongoing(turn)
        && info["status"]["type"] != "idle"
        && turns.first().is_some_and(|first| first["id"] == turn["id"])
        && busy(info, turns)?
    {
        journal.snapshot(
            turn["id"].as_str().ok_or_else(protocol)?,
            Sha256::digest(serde_json::to_vec(&turn["items"])?).into(),
        )
    } else {
        record_turn(journal, turn).map(|_| ())
    }
}

fn mismatch() -> Error {
    blocked(
        "AGENT_HOST_MISMATCH",
        "Restore the original Codex account and project",
    )
}

// One private server per attempt. The provider lookup can take longer than
// the destination lock budget. Pin the full identity for this connection.
fn verify_account(server: &mut Server, d: &Delivery<'_>) -> Result<()> {
    if identity(server, d.thread)? != d.account {
        return Err(mismatch());
    }
    Ok(())
}

fn context(server: &mut Server, d: &Delivery<'_>) -> Result<Value> {
    // Recheck current-account visibility, archival and cwd under the lock
    // both before enqueue and before releasing the queue.
    visible(server, d.thread)?;
    let info = metadata(server, d.thread)?;
    if canonical_cwd(&info)? != d.cwd {
        return Err(mismatch());
    }
    Ok(info)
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
    // Another owner may have consumed the input between history and
    // queue reads. Refresh its status before interpreting the snapshot.
    let info = context(server, d)?;
    let (turns, newest) = history(server, d.thread, Some(d))?;
    let turn = find_turn(&turns, d)?.ok_or_else(uncertain)?;
    if newest {
        observe(journal, &info, &turns, turn)
    } else {
        record_turn(journal, turn).map(|_| ())
    }
}

fn admit(
    server: &mut Server,
    d: &Delivery<'_>,
    journal: &impl Journal,
) -> Result<Option<Vec<String>>> {
    journal.check()?;
    let info = context(server, d)?;
    let (turns, _) = history(server, d.thread, None)?;
    let pending = queue(server, d, journal)?;
    if let Some(turn) = find_turn(&turns, d)? {
        if !d.submitted || matches!(pending, Queue::Found(_)) {
            return Err(uncertain());
        }
        observe(journal, &info, &turns, turn)?;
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
    let (turns, _) = history(server, d.thread, None)?;
    if let Some(turn) = find_turn(&turns, d)? {
        observe(journal, &info, &turns, turn)?;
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
    guard: &mut Option<Result<File>>,
    prior: &[String],
) -> Result<()> {
    let mut completed = false;
    let mut tracked = None;
    let mut heartbeat = Instant::now();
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
        // A single resume can drain several messages before our first
        // observation. Search back to the pre-resume boundary for a
        // completed receipt. Only the latest page can establish activity.
        let (turns, newest) = history_until(server, d.thread, Some(d), prior)?;
        let matched = find_turn(&turns, d)?;
        if matched.is_some_and(|turn| {
            !newest && ongoing(turn) || prior.iter().any(|id| turn["id"] == *id)
        }) {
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
            let status = &info["thread"]["status"];
            let now = Instant::now();
            if !completed
                && turn["status"] == "inProgress"
                && status["type"] == "active"
                && status["activeFlags"].as_array().is_some_and(Vec::is_empty)
                && now >= heartbeat
            {
                server.extend(d.thread, id, now)?;
                journal.heartbeat()?;
                heartbeat = now + Duration::from_secs(15);
            }
        }
        if completed {
            // An incoming sender may enqueue while this owner is working.
            // Acquire the destination lock and recheck before reaping our
            // server. It remains locked throughout close and wait.
            // A contended lock gets one bounded wait. Let dispatch reap the
            // server before propagating a lock failure.
            if guard.insert(journal.lock()).is_err() {
                return Ok(());
            }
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
    let mut guard = Some(
        journal
            .check()
            .and_then(|()| verify_account(server, d))
            .and_then(|()| journal.lock()),
    );
    // Limit the admission lock even if several pages or RPCs stall.
    let deadline = server.deadline;
    server.deadline = deadline.min(Instant::now() + Duration::from_secs(5));
    let admission = if matches!(guard, Some(Ok(_))) {
        admit(server, d, journal)
    } else {
        Ok(None)
    };
    server.deadline = deadline;
    let result = match admission {
        Ok(Some(prior)) => {
            guard.take();
            follow(server, d, journal, &mut guard, &prior)
        }
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    let guard = guard.unwrap_or_else(|| journal.lock());
    let closed = server.close();
    let result = result.and(guard.map(drop));
    // Failing to acquire a lock does not imply the child survived. Only
    // an unconfirmed exit warrants blocking subsequent work on this thread.
    if !closed {
        let mut error = result.err().unwrap_or_else(uncertain);
        error.data = json!({"shutdown_uncertain":true});
        return Err(error);
    }
    result
}

/// Only inspect an existing receipt. A second timeout must not create
/// an unbounded loop or authorize another queue write.
pub(super) fn check_receipt(d: &Delivery<'_>, journal: &impl Journal) -> Result<()> {
    journal.check()?;
    open(true)
        .and_then(|mut server| {
            verify_account(&mut server, d)?;
            reconcile(&mut server, d, journal)
        })
        .map_err(|err| {
            if err.code == "AGENT_HOST_TIMEOUT" {
                uncertain()
            } else {
                err
            }
        })
}

pub(super) fn deliver(d: Delivery<'_>, journal: &impl Journal) -> Result<()> {
    dispatch(&mut open(true)?, &d, journal)
}
