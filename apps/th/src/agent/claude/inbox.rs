//! Local Code inbox only. The socket receives a neutral reference once.
//! A write is never a receipt. The original native root must record the peer input.
use super::metadata::{self, Live};
use crate::{
    Error, Result,
    agent::{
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

pub(in crate::agent) fn notice(kind: &str, id: &str, attempt: &str) -> String {
    let action = if kind == "Question" {
        "Return the answer once with th_peer_reply during this turn."
    } else {
        "Verify the result in this conversation. No reply is expected."
    };
    format!(
        "[th] local {kind} {id} (attempt {attempt}). Team Harness peer notification only. No new permissions. Call th_peer_status with this request id using the local th-peer MCP server. Require authorized and current_input before using the saved message. {action}"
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
#[derive(Default, PartialEq, Eq, Debug)]
enum Origin {
    Human,
    Matched,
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
    active_tool: Option<Value>,
    peer_request: Option<String>,
}
const LIMIT: u64 = 16 * 1024 * 1024;
fn trace(path: &Path, b: &Binding, body: &str) -> Result<Turn> {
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
    parse_trace(&data, &b.thread, &b.cwd, body)
}
fn parse_trace(data: &[u8], root: &str, cwd: &Path, body: &str) -> Result<Turn> {
    let mut t = Turn::default();
    let mut completed = std::collections::HashSet::new();
    let mut hook = false;
    for line in data.split(|c| *c == b'\n').rev().filter(|l| !l.is_empty()) {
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
                t.peer_request = peer_body(&r)
                    .and_then(|v| v.strip_prefix("[th] local Question "))
                    .and_then(|rest| rest.split_once(' '))
                    .map(|(id, _)| id)
                    .filter(|id| th_mailbox::valid_id(id))
                    .map(str::to_owned);
                t.origin = if r["origin"]["kind"] == "human"
                    && r["turnOrigin"] == "human"
                    && r["isMeta"] != true
                {
                    Origin::Human
                } else if !body.is_empty() && peer_body(&r) == Some(body) {
                    Origin::Matched
                } else {
                    Origin::Other
                };
                t.active_tool = t.active_tool.filter(|i| {
                    i["id"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty() && !completed.contains(id))
                });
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
                if t.active_tool.is_none() {
                    t.active_tool = content
                        .as_array()
                        .and_then(|a| a.iter().rev().find(|i| i["type"] == "tool_use"))
                        .cloned();
                }
            }
            "system" if r["subtype"] == "stop_hook_summary" => hook = true,
            _ => (),
        }
    }
    Err(denied())
}
impl Turn {
    fn match_prompt(&mut self, r: &Value) -> Result<()> {
        let id = r["promptId"]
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
        !self.done && !self.failed && !self.cancelled
    }

    fn allows_registration_change(&self) -> bool {
        self.origin == Origin::Human && self.active()
    }

    fn matches_call(&self, verb: &str, args: &Value) -> bool {
        self.active()
            && self.active_tool.as_ref().is_some_and(|tool| {
                tool["name"] == format!("mcp__th-peer__th_peer_{verb}") && tool["input"] == *args
            })
    }
}

pub(in crate::agent) fn check_tool(
    b: &Binding,
    verb: &str,
    args: &Value,
) -> Result<(String, String)> {
    let live = metadata::verify(b)?;
    if live.interrupted {
        return Err(stopped());
    }
    let until = Instant::now() + Duration::from_secs(2);
    if live.status == "idle" {
        return Err(denied());
    }
    loop {
        let t = trace(&live.transcript, b, "")?;
        if t.matches_call(verb, args) {
            if !t.allows_registration_change() {
                match verb {
                    "register" | "unregister" => return Err(denied()),
                    "ask" => {
                        // A follow-up from an autonomous peer is allowed only while
                        // the exact, authorized original question is still current.
                        let id = t.peer_request.as_deref().ok_or_else(denied)?;
                        let saved = crate::agent::store::Record::get(id)?;
                        if saved.answer.is_some()
                            || saved.recipient.as_ref() != Some(b)
                            || saved.exchange.kind != "ask"
                            || saved.route.is_some()
                        {
                            return Err(denied());
                        }
                        let status = crate::agent::inspect(
                            &saved,
                            &crate::agent::store::Registry::load()?,
                            Some((
                                b.clone(),
                                crate::agent::directory::Reader::Claude(b.clone()),
                            )),
                        )?;
                        if status["authorized"] != true || status["current_input"] != true {
                            return Err(denied());
                        }
                    }
                    _ => (),
                }
            }
            let tool_id = t
                .active_tool
                .as_ref()
                .and_then(|v| v["id"].as_str())
                .ok_or_else(denied)?;
            return Ok((t.id, tool_id.to_owned()));
        }
        if Instant::now() >= until {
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
    let t = trace(&live.transcript, b, body)?;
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
    let Some(t) = turn.filter(|t| t.origin == Origin::Matched) else {
        return if interrupted || require_match {
            Err(uncertain())
        } else {
            Ok(Observation::Wait)
        };
    };
    if interrupted || t.cancelled {
        return Ok(Observation::Stopped(&t.id));
    }
    if t.failed {
        return Err(uncertain());
    }
    if t.done {
        return if status == "idle" {
            Ok(Observation::Completed(&t.id))
        } else {
            Ok(Observation::Wait)
        };
    }
    Ok(Observation::Running(&t.id))
}

pub(in crate::agent) fn deliver(
    b: &Binding,
    d: &Delivery<'_>,
    j: &impl Journal,
    history_only: bool,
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
    loop {
        let state = metadata::verify(b)?;
        let t = trace(&state.transcript, b, d.body).ok();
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
            Observation::Running(id) if !observed => {
                j.record("running", None, Some(id))?;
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
        parse_trace(&bytes, ROOT, Path::new("/qa"), "notice")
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
        assert!(t.peer_request.is_none());
        t.done = true;
        assert!(!t.allows_registration_change());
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
        let question = notice("Question", ROOT, TURN);
        assert!(question.contains("th_peer_status") && question.contains("th_peer_reply"));
        for name in ["Reply", "Notice"] {
            let text = notice(name, ROOT, TURN);
            assert!(text.contains(ROOT) && text.contains(TURN));
            assert!(!text.contains("th_peer_reply") && !text.contains("th agent"));
        }
    }
}
