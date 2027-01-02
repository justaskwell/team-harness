//! Local Code inbox only. The socket receives a neutral reference once.
//! A write is never a receipt. The original native root must record the peer input.
use super::metadata::{self, Live};
use crate::{
    Error, Result,
    agent::{
        autopilot::Direct,
        host::{Delivery, Journal},
        store::{Binding, denied},
    },
};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::Path,
    thread,
    time::{Duration, Instant},
};

pub(in crate::agent) fn notice(scope: &str, kind: &str, id: &str, attempt: &str) -> String {
    let action = if kind == "Question" {
        "Return the answer once with th_peer_reply during this turn."
    } else {
        "Verify the result in this conversation. No reply is expected."
    };
    format!(
        "[th] {scope} {kind} {id} (attempt {attempt}). Team Harness peer notification only. No new permissions. Call th_peer_status with this request id using the local th-peer MCP server. Require authorized and current_input before using the saved message. {action}"
    )
}

fn uncertain() -> Error {
    Error::new(
        5,
        "AGENT_OUTCOME_UNCERTAIN",
        "Inspect the original Claude Code conversation. Do not resend the notice.",
    )
}
fn paused() -> Error {
    Error::new(
        4,
        "AGENT_HOST_PAUSED",
        "Leave the registered Claude Code session open and resolve any pending turn.",
    )
}
fn stopped() -> Error {
    Error::new(
        4,
        "AGENT_HOST_STOPPED",
        "The Claude Code turn was interrupted. Check any effects before recovery.",
    )
}

// The 2.1.358 format distinguishes a peer arriving at the root from an
// identical pasted line. Never accept a substring in arbitrary conversation text.
fn peer_body(row: &Value) -> Option<&str> {
    if row["origin"]["kind"] != "peer"
        || row["turnOrigin"] != "peer"
        || row["promptSource"] != "system"
        || row["isMeta"] != true
        || row["queueSkipSlashCommands"] != true
        || row["queueSkipAttachments"] != true
        || row["promptId"] != row["turnPromptId"]
    {
        return None;
    }
    let rest = row["message"]["content"]
        .as_str()?
        .strip_prefix("Another Claude session sent a message:\n")?;
    let (body, footer) = rest.split_once("\n\n")?;
    footer
        .starts_with("This came from another Claude session")
        .then_some(body)
}
struct PeerInput {
    id: String,
    local: bool,
    reply: bool,
}

fn peer_input(r: &Value) -> Option<PeerInput> {
    let (scope, rest) = peer_body(r)?.strip_prefix("[th] ")?.split_once(' ')?;
    let (kind, rest) = rest.split_once(' ')?;
    let (id, _) = rest.split_once(' ')?;
    (matches!(scope, "local" | "team")
        && matches!(kind, "Question" | "Reply")
        && th_mailbox::valid_id(id))
    .then(|| PeerInput {
        id: id.to_owned(),
        local: scope == "local",
        reply: kind == "Reply",
    })
}

#[derive(Default, PartialEq, Eq, Debug)]
enum Origin {
    Human,
    Matched,
    Earlier,
    #[default]
    Other,
}
#[derive(Default)]
struct Turn {
    id: String,
    origin: Origin,
    done: bool,
    failed: bool,
    cancelled: bool,
    pending: Vec<Value>,
    peer: Option<PeerInput>,
    direct: Option<Direct>,
    job_prompt: Option<String>,
}
const LIMIT: u64 = 16 * 1024 * 1024;
// Only a delivery worker with an already recorded native turn may look
// behind the current prompt. Tool authorization always reads the latest turn.
fn trace(path: &Path, b: &Binding, body: &str, receipt: Option<&str>) -> Result<Turn> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                .bits()
                .cast_signed(),
        )
        .open(path)
        .map_err(|_| denied())?;
    let m = f.metadata().map_err(|_| denied())?;
    if !m.is_file()
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.nlink() != 1
        || m.mode() & 0o077 != 0
        || m.len() > LIMIT
    {
        return Err(denied());
    }
    let mut data = Vec::new();
    f.take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| denied())?;
    if data.len() as u64 > LIMIT || !data.ends_with(b"\n") {
        return Err(denied());
    }
    parse_trace(&data, &b.thread, &b.cwd, body, receipt)
}
fn parse_trace(
    data: &[u8],
    root: &str,
    cwd: &Path,
    body: &str,
    receipt: Option<&str>,
) -> Result<Turn> {
    if receipt.is_some_and(|id| !th_mailbox::valid_id(id) || body.is_empty()) {
        return Err(denied());
    }
    let mut t = Turn::default();
    let mut historical = false;
    let mut completed = std::collections::HashSet::new();
    let mut issued = std::collections::HashSet::new();
    let mut hook = false;
    let mut lines = data.split(|c| *c == b'\n').rev().filter(|l| !l.is_empty());
    while let Some(line) = lines.next() {
        let r: Value = serde_json::from_slice(line).map_err(|_| denied())?;
        let ty = r["type"].as_str().unwrap_or_default();
        if !matches!(ty, "user" | "assistant" | "system") {
            continue;
        }
        if r["isSidechain"] == true {
            continue;
        }
        if r["sessionId"] != root || r["isSidechain"] != false || r["cwd"].as_str() != cwd.to_str()
        {
            return Err(denied());
        }
        let message = &r["message"];
        let content = &message["content"];
        match ty {
            "user" => {
                if t.native_context(&r)? {
                    continue;
                }
                if let Some(results) = content.as_array()
                    && !results.is_empty()
                    && results.iter().all(|i| i["type"] == "tool_result")
                {
                    t.check_references(&r)?;
                    for result in results {
                        completed.insert(
                            result["tool_use_id"]
                                .as_str()
                                .ok_or_else(denied)?
                                .to_owned(),
                        );
                    }
                    continue;
                }
                t.match_prompt(&r)?;
                if receipt.is_some_and(|id| id != t.id) {
                    // Do not reconcile an ambiguous second copy of the notice.
                    if peer_body(&r) == Some(body) {
                        return Err(uncertain());
                    }
                    t = Turn::default();
                    historical = true;
                    completed.clear();
                    issued.clear();
                    hook = false;
                    continue;
                }
                t.peer = peer_input(&r);
                t.origin = if historical {
                    if peer_body(&r) != Some(body) {
                        return Err(uncertain());
                    }
                    Origin::Earlier
                } else if r["origin"]["kind"] == "human"
                    && r["turnOrigin"] == "human"
                    && r["isMeta"] != true
                {
                    t.capture_human(&r, || previous_prompt(lines, root, cwd));
                    Origin::Human
                } else if !body.is_empty() && peer_body(&r) == Some(body) {
                    Origin::Matched
                } else {
                    Origin::Other
                };
                t.failed |= hook && !t.done;
                return Ok(t);
            }
            "assistant" => {
                if message["stop_reason"] == "end_turn" {
                    t.done = true;
                }
                if message["stop_reason"] == "refusal" || r["isApiErrorMessage"] == true {
                    t.failed = true;
                }
                t.check_references(&r)?;
                t.tools(content, &completed, &mut issued)?;
            }
            "system" if r["subtype"] == "stop_hook_summary" => hook = true,
            _ => (),
        }
    }
    Err(denied())
}
// Only a direct, unambiguous root message can release a private job result.
// A pasted peer envelope must not be treated as a personal read request.
fn job_prompt(row: &Value) -> Option<String> {
    let text = human_text(row)?;
    let body = text.trim_start();
    (row["message"]["role"] == "user"
        && row["origin"]["from"].is_null()
        && row["queueSkipSlashCommands"] != true
        && row["queueSkipAttachments"] != true
        && !body.is_empty()
        && !body.starts_with("[th]")
        && !body.starts_with("Another Claude session sent a message:"))
    .then(|| Direct::fingerprint(text))
}

fn human_text(row: &Value) -> Option<&str> {
    if row["promptSource"] == "system"
        || row["turnPromptId"]
            .as_str()
            .is_some_and(|id| row["promptId"] != id)
    {
        return None;
    }
    let body = &row["message"]["content"];
    body.as_str().or_else(|| {
        let [item] = body.as_array()?.as_slice() else {
            return None;
        };
        (item["type"] == "text")
            .then(|| item["text"].as_str())
            .flatten()
    })
}

// Bind a free-form reply only to the preceding completed human prompt in
// the same root. A missing or ambiguous predecessor needs an explicit ID.
fn previous_prompt<'a>(
    lines: impl Iterator<Item = &'a [u8]>,
    root: &str,
    cwd: &Path,
) -> Option<String> {
    let mut done = false;
    for line in lines.take(512) {
        let r: Value = serde_json::from_slice(line).ok()?;
        if r["isSidechain"] == true || !matches!(r["type"].as_str(), Some("user" | "assistant")) {
            continue;
        }
        if r["sessionId"] != root
            || r["isSidechain"] != false
            || r["cwd"].as_str() != cwd.to_str()
            || r["interruptedByCancel"] == true
        {
            return None;
        }
        if r["type"] == "assistant" {
            done |= r["message"]["stop_reason"] == "end_turn";
        } else if !r["message"]["content"]
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.iter().all(|v| v["type"] == "tool_result"))
        {
            let id = r["promptId"].as_str()?;
            return (done
                && r["origin"]["kind"] == "human"
                && r["turnOrigin"] == "human"
                && r["isMeta"] != true
                && th_mailbox::valid_id(id))
            .then(|| Direct::fingerprint(id));
        }
    }
    None
}
impl Turn {
    fn capture_human(&mut self, row: &Value, previous: impl FnOnce() -> Option<String>) {
        let pending = |name: &str| self.pending.iter().any(|tool| tool["name"] == name);
        if pending("mcp__th-peer__th_peer_autopilot") {
            self.direct = Some(Direct {
                turn: Direct::fingerprint(&self.id),
                previous: previous(),
                body: human_text(row).map(Direct::fingerprint),
            });
        }
        if pending("mcp__th-peer__th_peer_job") {
            self.job_prompt = job_prompt(row);
        }
    }

    fn check_references(&mut self, r: &Value) -> Result<()> {
        for id in [r.get("promptId"), r.get("turnPromptId")]
            .into_iter()
            .flatten()
        {
            self.pin(id)?;
        }
        Ok(())
    }
    fn match_prompt(&mut self, r: &Value) -> Result<()> {
        self.pin(&r["promptId"])
    }
    fn pin(&mut self, id: &Value) -> Result<()> {
        let id = id
            .as_str()
            .filter(|s| th_mailbox::valid_id(s))
            .ok_or_else(denied)?;
        if !self.id.is_empty() && self.id != id {
            return Err(denied());
        }
        id.clone_into(&mut self.id);
        Ok(())
    }

    // Code 2.1.358 appends a cancellation row to the interrupted prompt.
    // The next input can have its own companion reminder. Neither row is a
    // new user instruction or sufficient proof of an earlier peer message.
    fn native_context(&mut self, r: &Value) -> Result<bool> {
        let cancel = r["interruptedByCancel"] == true;
        let companion = r["turnCompanion"] == true;
        if !cancel && !companion {
            return Ok(false);
        }
        if r["entrypoint"] != "claude-desktop"
            || r["message"]["role"] != "user"
            || r.get("origin").is_some()
            || r.get("turnOrigin").is_some()
            || r.get("turnPromptId").is_some()
            || cancel == companion
            || (cancel && (r["rowSource"] != "harness" || self.cancelled))
            || (companion && r["isMeta"] != true)
        {
            return Err(denied());
        }
        self.match_prompt(r)?;
        self.cancelled |= cancel;
        Ok(true)
    }

    fn active(&self) -> bool {
        self.origin != Origin::Earlier && !self.done && !self.failed && !self.cancelled
    }

    fn allows_registration_change(&self) -> bool {
        self.origin == Origin::Human && self.active()
    }

    // A peer can continue its own local run on a question or the return
    // turn. Starting one or choosing a new roster needs a human turn.
    fn follow_up(&self, verb: &str, args: &Value) -> Result<&PeerInput> {
        let peer = self.peer.as_ref().ok_or_else(denied)?;
        let allowed = match verb {
            "ask" | "find" => !peer.reply,
            "autopilot" => {
                peer.local
                    && matches!(
                        args["input"]["action"].as_str(),
                        Some("status" | "send" | "decide" | "stop" | "narrow" | "assess")
                    )
            }
            _ => false,
        };
        (self.active() && allowed)
            .then_some(peer)
            .ok_or_else(denied)
    }

    // One assistant turn may emit several tool calls, either in one
    // content block or successive rows. Results close only their own IDs.
    fn tools(
        &mut self,
        content: &Value,
        completed: &std::collections::HashSet<String>,
        issued: &mut std::collections::HashSet<String>,
    ) -> Result<()> {
        for item in content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| i["type"] == "tool_use")
        {
            let id = item["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(denied)?;
            if !issued.insert(id.to_owned()) {
                return Err(denied());
            }
            if !completed.contains(id) {
                if self.pending.len() >= 128 {
                    return Err(denied());
                }
                self.pending.push(item.clone());
            }
        }
        Ok(())
    }

    fn unique_call(&self, verb: &str, args: &Value) -> Result<Option<String>> {
        if !self.active() {
            return Ok(None);
        }
        let name = format!("mcp__th-peer__th_peer_{verb}");
        let mut calls = self
            .pending
            .iter()
            .filter(|t| t["name"] == name && t["input"] == *args);
        let Some(first) = calls.next() else {
            return Ok(None);
        };
        if verb == "job" && (self.origin != Origin::Human || self.job_prompt.is_none()) {
            return Err(denied());
        }
        if calls.next().is_some() {
            return Err(denied());
        }
        Ok(Some(first["id"].as_str().ok_or_else(denied)?.to_owned()))
    }

    #[cfg(test)]
    fn matches_call(&self, verb: &str, args: &Value) -> bool {
        self.unique_call(verb, args).is_ok_and(|v| v.is_some())
    }
}

// No permission is conveyed by a peer. Resolve the alias on this device,
// and compare all route fields, including account, application and workspace.
fn matches_scope(saved: Option<&crate::agent::store::Route>, alias: Option<&str>) -> Result<bool> {
    match (saved, alias) {
        (None, None) => Ok(true),
        (Some(route), Some(name)) => {
            let c = crate::agent::directory::named_connection(name)?;
            Ok(crate::agent::store::Route::new(&c, &route.device) == *route)
        }
        _ => Ok(false),
    }
}

#[derive(PartialEq, Eq)]
pub(in crate::agent) struct ToolCall {
    prompt: String,
    tool: String,
    pub peer_request: Option<String>,
    pub direct: Option<Direct>,
    reply: bool,
}

pub(in crate::agent) fn check_tool(
    b: &Binding,
    verb: &str,
    args: &Value,
    expected: Option<&ToolCall>,
) -> Result<ToolCall> {
    let live = metadata::verify(b)?;
    if live.interrupted {
        return Err(stopped());
    }
    let until = Instant::now() + Duration::from_secs(2);
    if live.status == "idle" {
        return Err(denied());
    }
    loop {
        let t = trace(&live.transcript, b, "", None)?;
        if let Some(tool_id) = t.unique_call(verb, args)? {
            let mut call = ToolCall {
                prompt: t.id.clone(),
                tool: tool_id,
                peer_request: None,
                direct: None,
                reply: false,
            };
            if !t.allows_registration_change() {
                match verb {
                    "register" | "unregister" | "invite" | "recover" | "cancel" => {
                        return Err(denied());
                    }
                    "status"
                        if args.get("id").and_then(Value::as_str).is_some_and(|id| {
                            crate::agent::invite::reserved(id).unwrap_or(true)
                        }) =>
                    {
                        return Err(denied());
                    }
                    "ask" | "find" | "autopilot" => {
                        let peer = t.follow_up(verb, args)?;
                        let saved = crate::agent::store::Record::get(&peer.id)?;
                        if saved.answer.is_some() != peer.reply
                            || saved.endpoint(peer.reply) != Some(b)
                            || saved.exchange.kind != "ask"
                            || peer.local != saved.route.is_none()
                            || !matches_scope(
                                saved.route.as_ref(),
                                args.get("team").and_then(Value::as_str),
                            )?
                        {
                            return Err(denied());
                        }
                        let a = saved.attempt(peer.reply).ok_or_else(denied)?;
                        let matched = trace(&live.transcript, b, &saved.body(peer.reply), None)?;
                        if saved.shutdown().is_some()
                            || !a.submitted
                            || !b.accepts_turn(a)
                            || a.stopped()
                            || a.stalled()
                            || a.turn_id.as_ref() != Some(&t.id)
                            || matched.id != t.id
                            || matched.origin != Origin::Matched
                            || matched.unique_call(verb, args)?.as_ref() != Some(&call.tool)
                            || !crate::agent::store::Registry::load()?.authorized(&saved)
                        {
                            return Err(denied());
                        }
                        call.peer_request = Some(peer.id.clone());
                        call.reply = peer.reply;
                    }
                    _ => (),
                }
            }
            if verb == "autopilot" && t.allows_registration_change() {
                call.direct = t.direct;
            }
            if verb == "job" {
                call.direct = Some(Direct {
                    turn: Direct::fingerprint(&t.id),
                    previous: None,
                    body: t.job_prompt,
                });
            }
            if expected.is_some_and(|first| first != &call) {
                return Err(denied());
            }
            return Ok(call);
        }
        // Never wait for a different call while holding a write lock.
        if expected.is_some() || Instant::now() >= until {
            return Err(Error::new(
                3,
                "AGENT_TOOL_UNVERIFIED",
                "Use the live root conversation's MCP tool.",
            ));
        }
        thread::sleep(Duration::from_millis(75));
    }
}
pub(in crate::agent) fn current(b: &Binding, body: &str, turn: Option<&str>) -> Result<bool> {
    let live = metadata::verify(b)?;
    let t = trace(&live.transcript, b, body, None)?;
    Ok(!live.interrupted
        && live.status != "idle"
        && t.origin == Origin::Matched
        && t.active()
        && Some(t.id.as_str()) == turn)
}

#[cfg(target_os = "macos")]
fn connect(live: &Live, b: &Binding) -> Result<UnixStream> {
    use nix::sys::socket::{getsockopt, sockopt::LocalPeerPid};
    let crate::agent::endpoint::Host::Claude(ref host) = b.host else {
        return Err(denied());
    };
    let s = UnixStream::connect(&live.socket).map_err(|_| paused())?;
    if getsockopt(&s, LocalPeerPid)
        .ok()
        .and_then(|p| u32::try_from(p).ok())
        != Some(host.code)
    {
        return Err(denied());
    }
    s.set_write_timeout(Some(Duration::from_secs(3)))?;
    Ok(s)
}
#[cfg(not(target_os = "macos"))]
fn connect(_: &Live, _: &Binding) -> Result<UnixStream> {
    Err(denied())
}

fn can_submit(interrupted: bool, status: &str) -> Result<()> {
    if interrupted {
        return Err(stopped());
    }
    if status != "idle" {
        return Err(paused());
    }
    Ok(())
}

fn submit(b: &Binding, d: &Delivery<'_>, j: &impl Journal, live: &Live) -> Result<()> {
    can_submit(live.interrupted, &live.status)?;
    let mut frame =
        serde_json::to_vec(&json!({"type":"user","message":{"role":"user","content":d.body}}))?;
    frame.push(b'\n');
    let mut stream = connect(live, b)?;
    let fresh = metadata::verify(b)?;
    can_submit(fresh.interrupted, &fresh.status)?;
    if fresh.socket != live.socket {
        return Err(paused());
    }
    j.check()?;
    j.record("submitting", None, None)?;
    j.check()?;
    if !j.eligible(d.attempt, d.body) {
        return Err(denied());
    }
    stream.write_all(&frame).map_err(|_| uncertain())
}

#[derive(Debug, PartialEq, Eq)]
enum Observation<'a> {
    Wait,
    Running(&'a str),
    Closing(&'a str),
    Completed(&'a str),
    Stopped(&'a str),
}

// A session-level interruption alone cannot identify the interrupted input.
// Claim the exact native prompt even if the first poll already saw Stop.
fn observation<'a>(
    turn: Option<&'a Turn>,
    interrupted: bool,
    status: &str,
    require_match: bool,
) -> Result<Observation<'a>> {
    let Some(t) = turn.filter(|t| matches!(t.origin, Origin::Matched | Origin::Earlier)) else {
        return if interrupted || require_match {
            Err(uncertain())
        } else {
            Ok(Observation::Wait)
        };
    };
    // Session-wide interruption and busy state describe the latest input.
    // Earlier work requires its own terminal evidence. It can never run again.
    if t.origin == Origin::Earlier {
        return if t.cancelled {
            Ok(Observation::Stopped(&t.id))
        } else if t.done && !t.failed && t.pending.is_empty() {
            Ok(Observation::Completed(&t.id))
        } else {
            Err(uncertain())
        };
    }
    if interrupted || t.cancelled {
        return Ok(Observation::Stopped(&t.id));
    }
    if t.failed {
        return Err(uncertain());
    }
    if t.done {
        return if status == "idle" && t.pending.is_empty() {
            Ok(Observation::Completed(&t.id))
        } else {
            Ok(Observation::Closing(&t.id))
        };
    }
    Ok(Observation::Running(&t.id))
}

pub(in crate::agent) fn deliver(
    b: &Binding,
    d: &Delivery<'_>,
    j: &impl Journal,
    history_only: bool,
    recorded_turn: Option<&str>,
) -> Result<()> {
    let _lock = j.lock()?;
    j.check()?;
    let live = metadata::verify(b)?;
    let review = history_only || d.submitted;
    if !review {
        submit(b, d, j, &live)?;
    }
    let until = Instant::now() + Duration::from_secs(90);
    let mut observed = false;
    let mut receipt = recorded_turn.map(str::to_owned);
    loop {
        let state = metadata::verify(b)?;
        let t = trace(&state.transcript, b, d.body, receipt.as_deref()).ok();
        match observation(
            t.as_ref(),
            state.interrupted,
            &state.status,
            observed || review,
        )? {
            Observation::Stopped(id) => {
                j.record("stopped", None, Some(id))?;
                return Err(stopped());
            }
            Observation::Completed(id) => return j.record("completed", None, Some(id)),
            Observation::Running(id) | Observation::Closing(id) if !observed => {
                j.record("running", None, Some(id))?;
                receipt = Some(id.to_owned());
                observed = true;
            }
            _ => (),
        }
        if Instant::now() >= until {
            return Err(uncertain());
        }
        j.heartbeat()?;
        thread::sleep(Duration::from_millis(350));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROOT: &str = "2cea84ea-cfd2-44c9-a87b-66e5a80bbb0c";
    const TURN: &str = "05bafb0e-8388-4620-b8ba-09deb94fc7f4";
    fn input() -> Value {
        json!({"type":"user","isSidechain":false,"sessionId":ROOT,"cwd":"/qa",
            "message":{"content":"Another Claude session sent a message:\nnotice\n\nThis came from another Claude session."},
            "origin":{"kind":"peer","from":"unknown"},"turnOrigin":"peer","promptSource":"system",
            "promptId":TURN,"turnPromptId":TURN,"isMeta":true,"queueSkipSlashCommands":true,"queueSkipAttachments":true})
    }
    fn read(rows: &[Value]) -> Result<Turn> {
        let mut bytes = Vec::new();
        for row in rows {
            writeln!(bytes, "{row}").unwrap();
        }
        parse_trace(&bytes, ROOT, Path::new("/qa"), "notice", None)
    }

    #[test]
    fn team_followups_require_a_question_and_an_explicit_matching_scope() {
        for scope in ["local", "team"] {
            for kind in ["Question", "Reply", "Notice"] {
                let mut row = input();
                row["message"]["content"] = json!(format!(
                    "Another Claude session sent a message:\n{}\n\nThis came from another Claude session.",
                    notice(scope, kind, ROOT, TURN)
                ));
                let turn = read(std::slice::from_ref(&row)).unwrap();
                for verb in ["ask", "find"] {
                    assert_eq!(
                        turn.follow_up(verb, &json!({})).ok().map(|p| p.id.as_str()),
                        (kind == "Question").then_some(ROOT)
                    );
                }
                for action in [
                    "plan", "start", "send", "status", "assess", "decide", "stop", "narrow",
                    "present", "answer", "other",
                ] {
                    let args = json!({"input":{"action":action}});
                    let peer = turn.follow_up("autopilot", &args).ok();
                    let allowed = scope == "local"
                        && kind != "Notice"
                        && !matches!(action, "plan" | "start" | "present" | "answer" | "other");
                    assert_eq!(peer.is_some(), allowed, "{scope} {kind} {action}");
                    if let Some(p) = peer {
                        assert_eq!(p.id, ROOT);
                        assert_eq!(p.reply, kind == "Reply");
                    }
                }
                row["turnOrigin"] = json!("human");
                assert!(peer_input(&row).is_none());
            }
        }
        assert!(matches_scope(None, None).unwrap());
        assert!(!matches_scope(None, Some("qa")).unwrap());
    }

    #[test]
    fn a_new_turn_cannot_hide_or_authorize_an_earlier_receipt() {
        let end = json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,"message":{"stop_reason":"end_turn"}});
        let mut next = input();
        next["promptId"] = json!(ROOT);
        next["turnPromptId"] = json!(ROOT);
        next["message"]["content"] = json!(
            "Another Claude session sent a message:\nother\n\nThis came from another Claude session."
        );
        let history = |rows: &[Value], id: &str| {
            let mut bytes = Vec::new();
            for r in rows {
                writeln!(bytes, "{r}").unwrap();
            }
            parse_trace(&bytes, ROOT, Path::new("/qa"), "notice", Some(id))
        };
        let rows = [input(), end.clone(), next.clone()];
        let fresh = read(&rows).unwrap();
        assert_eq!(fresh.origin, Origin::Other);
        assert_eq!(fresh.id, ROOT);
        let t = history(&rows, TURN).unwrap();
        assert!(t.origin == Origin::Earlier && !t.active() && !t.allows_registration_change());
        assert_eq!(
            observation(Some(&t), true, "busy", true).unwrap(),
            Observation::Completed(TURN)
        );
        let incomplete = history(&[input(), next.clone(), end.clone()], TURN).unwrap();
        assert!(observation(Some(&incomplete), false, "idle", true).is_err());
        let mut failure = end.clone();
        failure["message"]["stop_reason"] = json!("refusal");
        let refused = history(&[input(), failure, next.clone(), end.clone()], TURN).unwrap();
        assert!(observation(Some(&refused), false, "idle", true).is_err());
        assert!(history(&rows, "bogus").is_err());
        assert!(history(&rows, &crate::agent::store::uuid()).is_err());
        next["message"] = input()["message"].clone();
        assert!(history(&[input(), end, next], TURN).is_err());
    }

    #[test]
    fn original_input_must_be_a_native_peer_turn_with_the_exact_body() {
        let row = input();
        let t = read(std::slice::from_ref(&row)).unwrap();
        assert_eq!(t.id, TURN);
        assert_eq!(t.origin, Origin::Matched);
        for (key, val) in [
            ("isMeta", json!(false)),
            ("promptSource", json!("sdk")),
            ("turnOrigin", json!("human")),
            ("origin", json!({"kind":"human"})),
            ("turnPromptId", json!(ROOT)),
            ("queueSkipAttachments", json!(false)),
            ("queueSkipSlashCommands", json!(false)),
            (
                "message",
                json!({"content":"Another Claude session sent a message:\nnotice edited\n\nThis came from another Claude session."}),
            ),
        ] {
            let mut changed = row.clone();
            changed[key] = val;
            assert_ne!(
                read(&[row.clone(), changed]).unwrap().origin,
                Origin::Matched
            );
        }
        for (key, val) in [
            ("isSidechain", json!(true)),
            ("sessionId", json!(TURN)),
            ("cwd", json!("/elsewhere")),
        ] {
            let mut other = row.clone();
            other[key] = val;
            assert!(read(&[other]).is_err());
        }
    }

    #[test]
    fn native_tool_results_do_not_replace_a_turn_but_end_and_stop_block_it() {
        let mut tool = input();
        tool["message"] =
            json!({"content":[{"type":"tool_result","tool_use_id":"x","content":"notice"}]});
        let mut end = json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,"message":{"stop_reason":"end_turn"}});
        assert!(!read(&[input(), tool.clone()]).unwrap().done);
        assert!(read(&[input(), tool, end.clone()]).unwrap().done);
        end["message"]["stop_reason"] = json!("refusal");
        assert!(read(&[input(), end]).unwrap().failed);
    }
    #[test]
    fn stop_needs_this_exact_peer_input_even_before_the_first_worker_poll() {
        let t = read(&[input()]).unwrap();
        assert_eq!(
            observation(Some(&t), true, "idle", false).unwrap(),
            Observation::Stopped(TURN)
        );
        let unrelated = Turn::default();
        for missing in [None, Some(&unrelated)] {
            assert_eq!(
                observation(missing, true, "idle", false).unwrap_err().code,
                "AGENT_OUTCOME_UNCERTAIN"
            );
            assert!(observation(missing, false, "idle", true).is_err());
            assert_eq!(
                observation(missing, false, "idle", false).unwrap(),
                Observation::Wait
            );
        }
    }
    #[test]
    fn no_success_or_user_stop_from_a_hook_refusal_or_api_error_alone() {
        let hook = json!({"type":"system","subtype":"stop_hook_summary","sessionId":ROOT,"cwd":"/qa","isSidechain":false});
        let mut end = json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,"message":{"stop_reason":"end_turn"}});
        let t = read(&[input(), end.clone(), hook.clone()]).unwrap();
        assert_eq!(
            observation(Some(&t), false, "idle", true).unwrap(),
            Observation::Completed(TURN)
        );
        let mut error = end.clone();
        error["isApiErrorMessage"] = json!(true);
        end["message"]["stop_reason"] = json!("refusal");
        for row in [hook, end, error] {
            let t = read(&[input(), row]).unwrap();
            assert_eq!(
                observation(Some(&t), false, "idle", true).unwrap_err().code,
                "AGENT_OUTCOME_UNCERTAIN"
            );
        }
    }
    #[test]
    fn desktop_cancel_marker_closes_only_its_original_root_prompt() {
        let marker = json!({"type":"user","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "promptId":TURN,"entrypoint":"claude-desktop","rowSource":"harness","interruptedByCancel":true,
            "message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}});
        let failed_tool = json!({"type":"user","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "promptId":TURN,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","is_error":true}]}});
        let t = read(&[input(), failed_tool.clone(), marker.clone()]).unwrap();
        assert!(!t.active());
        assert_eq!(
            observation(Some(&t), false, "idle", true).unwrap(),
            Observation::Stopped(TURN)
        );
        assert!(!read(&[input(), failed_tool]).unwrap().cancelled);
        for (key, value) in [
            ("promptId", json!(ROOT)),
            ("rowSource", json!("human")),
            ("entrypoint", json!("cli")),
            ("sessionId", json!(TURN)),
        ] {
            let mut bad = marker.clone();
            bad[key] = value;
            assert!(read(&[input(), bad]).is_err());
        }
        for (key, value) in [
            ("interruptedByCancel", json!(false)),
            ("isSidechain", json!(true)),
        ] {
            let mut bad = marker.clone();
            bad[key] = value;
            assert!(!read(&[input(), bad]).unwrap().cancelled);
        }
        let t = read(&[input(), marker, input()]).unwrap();
        assert!(t.active());
    }

    #[test]
    fn a_companion_after_stop_cannot_replace_the_real_input_or_grant_access() {
        let row = json!({"type":"user","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "promptId":TURN,"entrypoint":"claude-desktop","isMeta":true,"turnCompanion":true,
            "message":{"role":"user","content":"system reminder"}});
        let t = read(&[input(), row.clone()]).unwrap();
        assert_eq!(t.origin, Origin::Matched);
        assert!(t.active() && !t.allows_registration_change());
        assert!(read(std::slice::from_ref(&row)).is_err());
        for (k, v) in [
            ("promptId", json!(ROOT)),
            ("isMeta", json!(false)),
            ("turnOrigin", json!("human")),
            ("interruptedByCancel", json!(true)),
        ] {
            let mut other = row.clone();
            other[k] = v;
            assert!(read(&[input(), other]).is_err());
        }
    }

    #[test]
    fn only_an_active_human_turn_permits_registration_changes() {
        let mut r = input();
        assert!(!read(&[r.clone()]).unwrap().allows_registration_change());
        r["origin"]["kind"] = json!("human");
        r["turnOrigin"] = json!("human");
        assert!(!read(&[r.clone()]).unwrap().allows_registration_change());
        r["isMeta"] = json!(false);
        let mut t = read(&[r]).unwrap();
        assert!(t.allows_registration_change());
        assert_ne!(t.origin, Origin::Matched);
        assert!(t.peer.is_none());
        t.done = true;
        assert!(!t.allows_registration_change());
    }

    #[test]
    fn autopilot_needs_the_exact_live_project_tool_and_human_origin_to_start() {
        let args = json!({"input":{"action":"start","run":ROOT,"proof":"approved"}});
        let tool = json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "message":{"content":[{"type":"tool_use","name":"mcp__th-peer__th_peer_autopilot",
            "id":"launch","input":args}]}});
        let peer = read(&[input(), tool.clone()]).unwrap();
        assert!(peer.matches_call("autopilot", &args));
        assert!(!peer.allows_registration_change());
        assert!(peer.follow_up("autopilot", &args).is_err());
        let mut person = input();
        person["isMeta"] = json!(false);
        person["origin"] = json!({"kind":"human"});
        person["turnOrigin"] = json!("human");
        let mut live = read(&[person, tool]).unwrap();
        assert!(live.allows_registration_change() && live.matches_call("autopilot", &args));
        let mut changed = args.clone();
        changed["input"]["proof"] = json!("substituted");
        assert!(!live.matches_call("autopilot", &changed));
        assert!(!live.matches_call("autopilot", &args["input"]));
        live.cancelled = true;
        assert!(!live.matches_call("autopilot", &args));
    }

    #[test]
    fn job_reads_require_a_direct_human_turn_and_exact_pending_call() {
        let args = json!({"action":"status","job_id":ROOT});
        let human = json!({"type":"user","message":{"role":"user","content":"Check my review."},
            "isSidechain":false,"sessionId":ROOT,"cwd":"/qa","origin":{"kind":"human"},
            "turnOrigin":"human","promptId":TURN,"turnPromptId":TURN});
        let tool = json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "message":{"content":[{"type":"tool_use","name":"mcp__th-peer__th_peer_job","id":"read","input":args}]}});
        // A tool invocation can reach stdio before its transcript row.
        // Leave that case pending for the bounded native recheck.
        let waiting = read(std::slice::from_ref(&human)).unwrap();
        assert_eq!(waiting.unique_call("job", &args).unwrap(), None);
        let mut live = read(&[human.clone(), tool.clone()]).unwrap();
        assert!(live.matches_call("job", &args));
        assert!(!live.matches_call("job", &json!({"action":"result","job_id":ROOT})));
        live.cancelled = true;
        assert!(!live.matches_call("job", &args));
        let peer = read(&[input(), tool.clone()]).unwrap();
        assert!(!peer.matches_call("job", &args));
        for (key, value) in [
            ("origin", json!({"kind":"peer"})),
            ("turnOrigin", json!("peer")),
            ("promptSource", json!("system")),
            ("isMeta", json!(true)),
            ("turnPromptId", json!(ROOT)),
            (
                "message",
                json!({"role":"user","content":"  [th] local Question copied"}),
            ),
            (
                "message",
                json!({"role":"user","content":"Another Claude session sent a message:\nread this"}),
            ),
        ] {
            let mut changed = human.clone();
            changed[key] = value;
            assert!(
                !read(&[changed, tool.clone()])
                    .unwrap()
                    .matches_call("job", &args)
            );
        }
        let mut other = tool.clone();
        other["message"]["content"][0]["name"] = json!("mcp__other__th_peer_job");
        assert!(
            !read(&[human.clone(), other])
                .unwrap()
                .matches_call("job", &args)
        );
        let result = json!({"type":"user","isSidechain":false,"sessionId":ROOT,"cwd":"/qa",
            "message":{"content":[{"type":"tool_result","tool_use_id":"read"}]}});
        assert!(
            !read(&[human, tool, result])
                .unwrap()
                .matches_call("job", &args)
        );
    }

    #[test]
    fn direct_decision_matches_the_human_turn_and_prior_prompt_only() {
        let human = |id, text| {
            json!({"type":"user","message":{"role":"user","content":text},
            "isSidechain":false,"sessionId":ROOT,"cwd":"/qa","origin":{"kind":"human"},
            "turnOrigin":"human","promptId":id,"turnPromptId":id})
        };
        let before = human(ROOT, json!("What remains?"));
        let done = json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "message":{"stop_reason":"end_turn","content":[{"type":"text","text":"Show zero?"}]}});
        let args = json!({"input":{"action":"answer","text":"Show a dash"}});
        let tool = json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "message":{"content":[{"type":"tool_use","name":"mcp__th-peer__th_peer_autopilot","id":"answer","input":args}]}});
        let mut answer = human(TURN, json!([{"type":"text","text":"Show a dash"}]));
        let live = read(&[before.clone(), done, answer.clone(), tool.clone()]).unwrap();
        assert!(live.matches_call("autopilot", &args));
        let proof = live.direct.unwrap();
        assert_eq!(proof.body, Some(Direct::fingerprint("Show a dash")));
        assert_eq!(proof.previous, Some(Direct::fingerprint(ROOT)));
        assert_eq!(proof.turn, Direct::fingerprint(TURN));
        assert!(
            read(&[before, answer.clone(), tool.clone()])
                .unwrap()
                .direct
                .unwrap()
                .previous
                .is_none()
        );
        answer["message"]["content"] =
            json!([{"type":"text","text":"Show a dash"},{"type":"text","text":"is a quote"}]);
        assert!(
            read(&[answer, tool.clone()])
                .unwrap()
                .direct
                .unwrap()
                .body
                .is_none()
        );
        let peer = read(&[input(), tool]).unwrap();
        assert!(peer.direct.is_none() && peer.follow_up("autopilot", &args).is_err());
    }

    #[test]
    fn parallel_project_reads_cannot_hide_or_authorize_a_peer_call() {
        let args = json!({"text":"sum","target":"review","request_id":ROOT});
        let ask = json!({"type":"tool_use","id":"question","name":"mcp__th-peer__th_peer_ask","input":args});
        let other =
            json!({"type":"tool_use","id":"read","name":"Read","input":{"file_path":"case.txt"}});
        let row = |items: Vec<Value>| json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,"message":{"content":items}});
        let result = |id: &str| {
            json!({"type":"user","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "message":{"content":[{"type":"tool_result","tool_use_id":id}]}})
        };
        let first = row(vec![ask.clone()]);
        let second = row(vec![other.clone()]);
        for entries in [
            vec![input(), first.clone(), second.clone()],
            vec![input(), row(vec![ask.clone(), other]), result("read")],
        ] {
            let live = read(&entries).unwrap();
            assert_eq!(
                live.unique_call("ask", &args).unwrap().as_deref(),
                Some("question")
            );
            assert!(!live.matches_call("ask", &json!({"text":"other"})));
            assert!(!live.allows_registration_change());
        }
        assert!(
            !read(&[input(), first.clone(), second, result("question")])
                .unwrap()
                .matches_call("ask", &args)
        );
        let mut identical = ask.clone();
        identical["id"] = json!("another");
        assert!(
            read(&[input(), first.clone(), row(vec![identical])])
                .unwrap()
                .unique_call("ask", &args)
                .is_err()
        );
        assert!(read(&[input(), first.clone(), first.clone()]).is_err());
        assert!(
            !read(&[input(), first, input()])
                .unwrap()
                .matches_call("ask", &args)
        );
    }

    #[test]
    fn concurrent_results_are_scoped_and_completion_requires_every_result() {
        let tool = |id: &str, name: &str| {
            json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,
            "message":{"content":[{"type":"tool_use","name":name,"input":{},"id":id}]}})
        };
        let result = |id: &str| {
            json!({"type":"user","sessionId":ROOT,"cwd":"/qa","isSidechain":false,"promptId":TURN,
            "message":{"content":[{"type":"tool_result","tool_use_id":id}]}})
        };
        let end = json!({"type":"assistant","sessionId":ROOT,"cwd":"/qa","isSidechain":false,"message":{"stop_reason":"end_turn"}});
        let ask = tool("q", "mcp__th-peer__th_peer_ask");
        let mut rows = vec![
            input(),
            ask.clone(),
            tool("a", "Read"),
            tool("b", "Read"),
            result("b"),
            result("a"),
        ];
        assert!(read(&rows).unwrap().matches_call("ask", &json!({})));
        rows.push(end.clone());
        let t = read(&rows).unwrap();
        assert!(!t.active());
        assert_eq!(
            observation(Some(&t), false, "idle", true).unwrap(),
            Observation::Closing(TURN)
        );
        rows.pop();
        rows.push(result("q"));
        assert!(!read(&rows).unwrap().matches_call("ask", &json!({})));
        rows.push(ask);
        assert!(read(&rows).is_err());
        rows.pop();
        rows.push(end.clone());
        let t = read(&rows).unwrap();
        assert_eq!(
            observation(Some(&t), false, "busy", true).unwrap(),
            Observation::Closing(TURN)
        );
        assert_eq!(
            observation(Some(&t), false, "idle", true).unwrap(),
            Observation::Completed(TURN)
        );
        for mut row in [end, result("q")] {
            row["turnPromptId"] = json!(ROOT);
            assert!(read(&[input(), row]).is_err());
        }
    }

    #[test]
    fn only_the_exact_unanswered_root_tool_can_act() {
        let mut assistant = input();
        assistant["type"] = json!("assistant");
        let args = json!({"id":ROOT});
        assistant["message"] = json!({"content":[{"type":"tool_use","id":"x","name":"mcp__th-peer__th_peer_status","input":args}]});
        let active = read(&[input(), assistant.clone()]).unwrap();
        assert!(active.matches_call("status", &args));
        assert!(!active.matches_call("register", &args));
        assert!(!active.matches_call("status", &json!({"id":TURN})));
        let mut done = input();
        done["message"] = json!({"content":[{"type":"tool_result","tool_use_id":"x"}]});
        assert!(
            !read(&[input(), assistant.clone(), done])
                .unwrap()
                .matches_call("status", &args)
        );
        assistant["message"]["content"][0]["name"] = json!("mcp__other__th_peer_status");
        assert!(
            !read(&[input(), assistant])
                .unwrap()
                .matches_call("status", &args)
        );
    }

    #[test]
    fn explicit_stop_cannot_reenter_the_busy_retry_queue() {
        for state in ["idle", "working"] {
            assert_eq!(
                can_submit(true, state).unwrap_err().code,
                "AGENT_HOST_STOPPED"
            );
        }
        assert_eq!(
            can_submit(false, "working").unwrap_err().code,
            "AGENT_HOST_PAUSED"
        );
        can_submit(false, "idle").unwrap();
    }

    #[test]
    fn notices_select_mcp_without_inviting_a_shell_or_repeat_answer() {
        let question = notice("local", "Question", ROOT, TURN);
        assert!(question.contains("th_peer_status") && question.contains("th_peer_reply"));
        for name in ["Reply", "Notice"] {
            let text = notice("local", name, ROOT, TURN);
            assert!(text.contains(ROOT) && text.contains(TURN));
            assert!(!text.contains("th_peer_reply") && !text.contains("th agent"));
        }
    }
}
