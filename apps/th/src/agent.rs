//! One local directory, explicit team enrollments and immutable routes.
mod delivery;
mod directory;
mod host;
mod listener;
mod mailbox;
mod polling;
mod store;
use crate::{Error, Result, daemon, page, workspace};
use clap::ArgMatches;
pub use delivery::worker;
use directory::{caller, owner, public, selected, value};
pub use listener::Listener;
use mailbox::{MAX_TEXT, TTL_SECS};
use serde_json::{Value, json};
use std::io::Read;
pub(crate) use store::compact_message;
use store::{Binding, Record, Registry, Route, denied, lock, now, parse, records, stale, uuid};
use th_mailbox::{Exchange, Profile, Reply};

pub fn readiness(op: &str) -> Result<()> {
    let reg = Registry::load()?;
    if op == "agent.find" && reg.peers.is_empty() {
        return Err(denied());
    }
    let binding = caller()?;
    if op != "agent.register" {
        reg.caller(&binding)?;
    }
    Ok(())
}

fn text(m: &ArgMatches) -> Result<String> {
    let mut s = value(m, "text").unwrap_or_default();
    if s == "-" {
        s.clear();
        std::io::stdin()
            .take(MAX_TEXT as u64 + 1)
            .read_to_string(&mut s)
            .map_err(|_| Error::input("INVALID_MESSAGE", "Supply UTF-8 on stdin."))?;
    }
    if s.trim().is_empty()
        || s.len() > MAX_TEXT
        || s.chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err(Error::input(
            "INVALID_MESSAGE",
            "Supply 1 to 8192 UTF-8 bytes. Use - to read stdin.",
        ));
    }
    Ok(s)
}
fn resolve<'a>(peers: impl Iterator<Item = &'a Profile>, target: &str) -> Result<&'a Profile> {
    let mut matches = peers.filter(|p| p.name == target || p.peer_id.eq_ignore_ascii_case(target));
    let err = || {
        Error::input(
            "AGENT_TARGET_REQUIRED",
            "Choose a unique active peer ID from th agent find in the same scope.",
        )
    };
    let p = matches.next().ok_or_else(err)?;
    if matches.next().is_some() {
        return Err(err());
    }
    Ok(p)
}

struct Send {
    id: String,
    kind: String,
    text: String,
    target: String,
    team: Option<workspace::TeamConnection>,
    binding: Binding,
}
impl Send {
    fn retry(&self) -> Result<Option<Record>> {
        let Some(r) = Record::load(&self.id)? else {
            if Record::compacted(&self.id)? {
                return Err(Error::new(
                    4,
                    "REQUEST_ID_RETIRED",
                    "This request was already resolved and its contents were removed. Check earlier effects.",
                ));
            }
            return Ok(None);
        };
        let same = match (&self.team, &r.route) {
            (None, None) => true,
            (Some(c), Some(route)) => Route::new(c, &route.device) == *route,
            _ => false,
        };
        if same
            && r.sender.as_ref() == Some(&self.binding)
            && r.exchange.text == self.text
            && r.exchange.kind == self.kind
            && r.target == self.target
        {
            return Ok(Some(r));
        }
        Err(Error::new(
            4,
            "REQUEST_ID_CONFLICT",
            "This request ID is bound to different inputs.",
        ))
    }
    fn save(self) -> Result<Record> {
        let before = Registry::load()?;
        let peer = before.caller(&self.binding)?;
        if let Some(r) = self.retry()? {
            return Ok(r);
        }
        let route = self.team.as_ref().map(|c| Route::new(c, &before.device));
        let (sender, recipient, binding) = if let (Some(c), Some(route)) = (&self.team, &route) {
            let source = selected(peer, route)?.profile.clone();
            let peers = mailbox::find(c)?;
            if !peers.contains(&source) {
                return Err(denied());
            }
            let dest = resolve(peers.iter(), &self.target)?.clone();
            if !dest.peer_id.eq_ignore_ascii_case(&self.target) {
                mailbox::verify_name(c, &dest)?;
            }
            let local = before.team_peer(route, &dest).map(|p| p.binding.clone());
            if dest.device_id == before.device && local.is_none() {
                return Err(denied());
            }
            (source, dest, local)
        } else {
            let p = resolve(before.peers.iter().map(|p| &p.profile), &self.target)?;
            if before.retired.contains(&self.target) {
                return Err(stale());
            }
            let dest = before
                .peers
                .iter()
                .find(|d| d.profile == *p)
                .ok_or_else(stale)?;
            (peer.profile.clone(), p.clone(), Some(dest.binding.clone()))
        };
        if sender.peer_id == recipient.peer_id {
            return Err(Error::input(
                "INVALID_RECIPIENT",
                "Choose a different peer.",
            ));
        }
        if let Some(target) = &binding {
            let verified = host::verify(&target.thread)?;
            if target.cwd != verified.cwd || target.account != verified.account {
                return Err(denied());
            }
        }
        let _reg = lock("registry")?;
        let _guard = lock(&self.id)?;
        if let Some(r) = self.retry()? {
            return Ok(r);
        }
        let issued = now();
        let entry = Exchange {
            request_id: self.id,
            sender,
            recipient,
            kind: self.kind,
            text: self.text,
            expires_at: issued + TTL_SECS,
            version: 0,
            received: false,
            reply: None,
            reply_received: false,
            cancelled: false,
            retired: false,
        };
        let r = Record {
            format: 1,
            issued,
            local_id: None,
            exchange: entry,
            sender: Some(self.binding),
            recipient: binding,
            target: self.target,
            route,
            answer: None,
            withdrawn: false,
            question: None,
            response: None,
            prior_attempts: Vec::new(),
            transfer_error: None,
            sending: false,
        };
        let live = Registry::load()?;
        if !live.authorized(&r) || live.peers != before.peers {
            return Err(stale());
        }
        r.save()?;
        Ok(r)
    }
}

fn stage(r: &Record) -> &str {
    if r.shutdown().is_some() {
        return "shutdown_uncertain";
    }
    if r.withdrawn || r.exchange.cancelled {
        return "withdrawn";
    }
    if r.exchange.retired {
        return "retired";
    }
    if r.expired() {
        return "expired";
    }
    let reply = r.answer.is_some();
    if let Some(a) = r.attempt(reply) {
        if a.stage == "completed" {
            if reply {
                return "reply_delivered";
            }
            return if r.exchange.kind == "ask" {
                "completed_without_reply"
            } else {
                "delivered"
            };
        }
        if a.error.as_deref() == Some("AGENT_OUTCOME_UNCERTAIN") {
            return "outcome_uncertain";
        }
        return &a.stage;
    }
    if reply {
        return "answer_saved";
    }
    if r.exchange.received {
        "received"
    } else if r.exchange.version > 0 {
        "stored"
    } else {
        "accepted"
    }
}
fn view(r: &Record, reg: &Registry, ready: bool) -> Value {
    let e = &r.exchange;
    let allowed = reg.authorized(r);
    let a = r.attempt(r.shutdown().unwrap_or_else(|| r.answer.is_some()));
    let state = stage(r);
    let access = r.route.as_ref().and_then(|route| route.access().err());
    let problem = (state == "shutdown_uncertain")
        .then_some("AGENT_SHUTDOWN_UNCERTAIN")
        .or_else(|| access.as_ref().map(|e| e.code.as_str()))
        .or_else(|| {
            a.and_then(|x| x.error.as_deref())
                .or(r.transfer_error.as_deref())
        });
    let next = match state {
        "shutdown_uncertain" => {
            "Check that the original host exited, then use th agent recover in a personal terminal. No message will be resubmitted."
        }
        "retired" => {
            "This exchange belongs to a retired registration. Review saved evidence without waking a replacement."
        }
        _ if access.is_some() => "Restore access to the original team before continuing.",
        "withdrawn" => {
            "Do not start work. Check for earlier effects and pending remote withdrawal."
        }
        "expired" => "Inspect available evidence. The retention period has ended.",
        "pending_approval" | "stopped" => {
            "Open the original conversation to check the pending decision or stop."
        }
        "completed_without_reply" => {
            "The original recipient can still reply. Check results before repeating any work."
        }
        "reply_delivered" | "delivered" => "Verify the result against the current goal.",
        _ if !allowed => "Check the original registrations, account and team access.",
        _ if !ready => "Delivery is paused. Use th daemon start when ready.",
        _ if problem.is_some() => {
            "Check the blocker and prior effects before using th agent recover."
        }
        _ => "Use th agent status with this request ID to inspect delivery.",
    };
    let attempt = |a: Option<&store::Attempt>| {
        a.map(|a|json!({"id":a.id,"stage":a.stage,"native_id":a.native_id,"turn_id":a.turn_id,"updated_at":a.updated,"blocker":a.error,"submission_possible":a.submitted}))
    };
    let prior = r
        .prior_attempts
        .iter()
        .map(|past| {
            json!({
                "direction":if past.reply {"reply"}else{"question"},
                "attempt":attempt(Some(&past.attempt))
            })
        })
        .collect::<Vec<_>>();
    let team = r.route.as_ref().map(|route| {
        route
            .resolve()
            .ok()
            .and_then(|c| c.record["alias"].as_str().map(str::to_owned))
            .unwrap_or_else(|| route.connection.clone())
    });
    let remote=r.route.as_ref().map(|route|json!({"connection_id":route.connection,"request_id":e.request_id,"retired":e.retired,"version":e.version,"stored":e.version>0,"received":e.received,"reply_saved":e.reply.is_some(),"reply_received":e.reply_received,"expires_at":e.expires_at,"withdrawn":e.cancelled,"withdrawal_pending":polling::withdrawal_pending(r)}));
    json!({"request_id":r.id(),"kind":e.kind,"stage":state,"sender":public(&e.sender),"recipient":public(&e.recipient),
        "issued_at":r.issued,"text":e.text,"cancelled":r.withdrawn||e.cancelled,"reply":r.answer,"question_attempt":attempt(r.question.as_ref()),"reply_attempt":attempt(r.response.as_ref()),
        "prior_attempts":prior,"team":team,"remote":remote,"listener_ready":ready,"next_action":next,"current_input":false,"authorized":allowed,"blocker":problem})
}
fn participant(b: Option<&Binding>, r: &Record) -> bool {
    b.is_some_and(|v| r.sender.as_ref() == Some(v) || r.recipient.as_ref() == Some(v))
}
fn inspect(r: &Record, reg: &Registry, caller: Option<(Binding, host::Reader)>) -> Result<Value> {
    let reply = r.answer.is_some();
    if let Some((b, mut reader)) = caller
        && r.endpoint(reply) == Some(&b)
        && let Some(attempt) = r.attempt(reply)
        && r.shutdown().is_none()
        && attempt.submitted
        && !attempt.stopped()
        && !attempt.stalled()
        && !matches!(
            attempt.error.as_deref(),
            Some("AGENT_HOST_STOPPED" | "AGENT_HOST_APPROVAL" | "AGENT_HOST_PAUSED")
        )
        && reg.authorized(r)
    {
        let current = reader.current(&attempt.id, &r.body(reply), attempt.turn_id.as_deref());
        let mut fresh = Record::get(r.id())?;
        if fresh.sender != r.sender
            || fresh.recipient != r.recipient
            || fresh.route != r.route
            || !fresh.exchange.same_request(&r.exchange)
        {
            return Err(stale());
        }
        let latest = Registry::load()?;
        let mut row = view(&fresh, &latest, daemon::listening());
        // A worker may refresh its lease while Codex answers. Compare the
        // complete receipt except for a forward tick of this one timestamp.
        if let Some(a) = fresh.slot(reply)
            && a.updated >= attempt.updated
        {
            a.updated = attempt.updated;
        }
        if fresh == *r && row["authorized"] == true && fresh.shutdown().is_none() {
            match current {
                Ok(live) => row["current_input"] = json!(live),
                Err(error) if row["blocker"].is_null() => {
                    row["blocker"] = json!(error.code);
                    row["next_action"] =
                        json!("Check the original Codex session and inspect status again.");
                }
                Err(_) => (),
            }
        }
        return Ok(row);
    }
    Ok(view(r, reg, daemon::listening()))
}
fn modify(op: &str, r: &mut Record, reg: &Registry, reply: Option<Reply>) -> Result<()> {
    match op {
        "agent.cancel" => {
            if !r.withdrawn {
                r.withdrawn = true;
                r.transfer_error = None;
            }
        }
        "agent.reply" => {
            let answer = reply.ok_or_else(denied)?;
            if !reg.authorized(r)
                || r.shutdown().is_some()
                || r.exchange.kind != "ask"
                || r.answer.is_none()
                    && r.question.as_ref().is_some_and(|a| {
                        a.stage != "completed"
                            && (a.stopped()
                                || a.stalled()
                                || a.error.as_deref() == Some("AGENT_HOST_PAUSED"))
                    })
            {
                return Err(denied());
            }
            if r.answer.as_ref().is_some_and(|a| a != &answer) {
                return Err(Error::new(
                    4,
                    "ANSWER_CONFLICT",
                    "A different answer was already saved.",
                ));
            }
            r.answer = Some(answer);
        }
        "agent.recover" => {
            if !reg.authorized(r) {
                return Err(denied());
            }
            let reply = r.answer.is_some();
            if let Some(a) = r.slot(reply)
                && !a.stopped()
                && a.owner.is_none()
            {
                a.retry = true;
            }
        }
        _ => return Err(denied()),
    }
    r.save()
}
fn retry_stopped(
    id: &str,
    attempt: &str,
    original: &Record,
    registry: &Registry,
    interactive: bool,
) -> Result<Value> {
    if !interactive || !registry.authorized(original) {
        return Err(denied());
    }
    let reply = original.answer.is_some();
    let previous = original.attempt(reply).ok_or_else(stale)?;
    if previous.id != parse(attempt)?
        || previous.stage != "stopped"
        || previous.owner.is_some()
        || previous.turn_id.is_none()
        || previous.error.as_deref() != Some("AGENT_HOST_STOPPED")
        || original.prior_attempts.len() >= 16
    {
        return Err(stale());
    }
    let reference = crate::runtime::prompt(
        "Enter the external receipt reference you verified shows no effect. Omit secrets. Leave blank to cancel.",
    )?;
    if reference.len() > 256
        || reference.contains(char::is_control)
        || matches!(
            reference.to_lowercase().as_str(),
            "" | "yes" | "y" | "no" | "n"
        )
    {
        return Err(Error::input(
            "EVIDENCE_REQUIRED",
            "Check the original effect in the external system before retrying.",
        ));
    }
    let e = &original.exchange;
    owner(
        interactive,
        &format!(
            "Retry stopped attempt {} for request {} from {} ({}, {}) to {} ({}, {}) once, based on receipt {}.",
            attempt,
            id,
            e.sender.name,
            e.sender.project,
            e.sender.revision,
            e.recipient.name,
            e.recipient.project,
            e.recipient.revision,
            reference
        ),
    )?;
    let reg_lock = lock("registry")?;
    let record_lock = lock(id)?;
    let reg = Registry::load()?;
    let mut r = Record::get(id)?;
    if &r != original || &reg != registry || !reg.authorized(&r) {
        return Err(stale());
    }
    let old = r.slot(reply).take().ok_or_else(stale)?;
    r.prior_attempts.push(store::Previous {
        reply,
        attempt: old,
        reference,
    });
    let mut replacement = store::Attempt::new();
    replacement.retry = true;
    *r.slot(reply) = Some(replacement);
    r.save()?;
    drop((record_lock, reg_lock));
    Ok(view(&r, &reg, daemon::notify_agent(id)))
}

// A shutdown barrier belongs to the destination, even after a withdrawal or
// a reply. Clearing it never retries the request or changes a recorded stop.
fn reconcile_shutdown(
    original: &Record,
    side: bool,
    attended: bool,
    require_owner: bool,
) -> Result<Record> {
    let a = original.attempt(side).ok_or_else(stale)?;
    let target = original.endpoint(side).ok_or_else(stale)?;
    let live = a.process_group.filter(|g| store::group_live(*g));
    if live.is_some() || a.process_group.is_none() {
        // A numeric group can outlive the original host. Confirm only
        // without a live worker, and re-acquire its lease after the prompt.
        drop(a.lease()?);
        let evidence = live.map_or_else(|| "No process group was recorded.".to_owned(),
            |g| format!("Process group {g} still exists. Verify that it no longer belongs to this attempt."));
        owner(
            attended,
            &format!(
                "{evidence} Confirm the original writing host for request {} attempt {} in {} has exited. Release the barrier without signaling a process or resubmitting.",
                original.id(),
                a.id,
                target.project.display()
            ),
        )?;
    } else if require_owner {
        owner(
            attended,
            &format!(
                "Reconcile the original host shutdown for request {} in {}.",
                original.id(),
                target.project.display()
            ),
        )?;
    }
    let _lease = a.lease()?;
    let _destination = lock(&format!("destination-{}", parse(&target.thread)?))?;
    let _reg = lock("registry")?;
    let _guard = lock(original.id())?;
    let mut r = Record::get(original.id())?;
    if &r != original || (live.is_none() && a.process_group.is_some_and(store::group_live)) {
        return Err(stale());
    }
    let attempt = r.slot(side).as_mut().ok_or_else(stale)?;
    attempt.owner = None;
    attempt.process_group = None;
    attempt.error = match attempt.stage.as_str() {
        "completed" => None,
        "stopped" => Some("AGENT_HOST_STOPPED".into()),
        "pending_approval" => Some("AGENT_HOST_APPROVAL".into()),
        _ if attempt.submitted => Some("AGENT_OUTCOME_UNCERTAIN".into()),
        _ => Some("AGENT_WORKER_FAILED".into()),
    };
    r.save()?;
    Ok(r)
}

// A transport failure cannot establish that the current conversation
// lacks access. Only an attended non-reply command can ask its owner.
fn receipt_caller(allow_owner: bool) -> Result<Option<(Binding, host::Reader)>> {
    match directory::caller_with_reader() {
        Ok(binding) => Ok(Some(binding)),
        Err(e)
            if !allow_owner
                && matches!(
                    e.code.as_str(),
                    "AGENT_HOST_RPC_FAILED"
                        | "AGENT_HOST_TIMEOUT"
                        | "AGENT_HOST_DISCONNECTED"
                        | "AGENT_HOST_PERMISSION_REQUIRED"
                        | "AGENT_HOST_STATE_UNAVAILABLE"
                        | "AGENT_HOST_UNAVAILABLE"
                ) =>
        {
            Err(e)
        }
        Err(_) => Ok(None),
    }
}

fn existing(op: &str, m: &ArgMatches, interactive: bool) -> Result<Value> {
    let id = parse(m.get_one::<String>("id").unwrap())?;
    let mut verified = receipt_caller(interactive && op != "agent.reply")?;
    let b = verified.as_ref().map(|(binding, _)| binding);
    let initial = Record::get(&id)?;
    let first = Registry::load()?;
    if op == "agent.recover"
        && let Some(attempt) = value(m, "retry-stopped")
    {
        return retry_stopped(&id, &attempt, &initial, &first, interactive);
    }
    if op == "agent.recover"
        && let Some(side) = initial.shutdown()
    {
        let resolved = reconcile_shutdown(&initial, side, interactive, !participant(b, &initial))?;
        return Ok(view(&resolved, &first, daemon::notify_agent(&id)));
    }
    let admitted = match op {
        "agent.reply" => b.is_some() && initial.recipient.as_ref() == b,
        "agent.cancel" => b.is_some() && initial.sender.as_ref() == b,
        _ => participant(b, &initial),
    };
    if !admitted {
        if op == "agent.reply" {
            return Err(denied());
        }
        owner(
            interactive,
            &format!(
                "{op} {id} from {} ({}, {}) to {} ({}, {}) at stage {}.",
                initial.exchange.sender.name,
                initial.exchange.sender.project,
                initial.exchange.sender.revision,
                initial.exchange.recipient.name,
                initial.exchange.recipient.project,
                initial.exchange.recipient.revision,
                stage(&initial)
            ),
        )?;
    }
    if op == "agent.status" {
        if !admitted && (Record::get(&id)? != initial || Registry::load()? != first) {
            return Err(stale());
        }
        return inspect(&initial, &first, verified);
    }
    if op == "agent.reply" && !first.authorized(&initial) {
        return Err(denied());
    }
    if op == "agent.reply"
        && initial.answer.is_none()
        && let Some((b, reader)) = verified.as_mut()
        && let Some(a) = &initial.question
        && a.submitted
        && a.stage != "completed"
        && (a.stopped()
            || a.stalled()
            || !reader.can_reply(
                &host::Delivery {
                    thread: &b.thread,
                    cwd: &b.cwd,
                    account: &b.account,
                    attempt: &a.id,
                    body: &initial.body(false),
                    submitted: true,
                },
                a.turn_id.as_deref(),
            )?)
    {
        return Err(denied());
    }
    drop(verified);
    let answer = if op == "agent.reply" {
        Some(Reply {
            text: text(m)?,
            outcome: value(m, "outcome").unwrap(),
        })
    } else {
        None
    };
    let reg_lock = lock("registry")?;
    let request_lock = lock(&id)?;
    let reg = Registry::load()?;
    let mut r = Record::get(&id)?;
    if (!admitted && (r != initial || reg != first))
        || op == "agent.reply"
            && r.question.as_ref().map(|a| &a.id) != initial.question.as_ref().map(|a| &a.id)
        || r.sender != initial.sender
        || r.recipient != initial.recipient
    {
        return Err(stale());
    }
    modify(op, &mut r, &reg, answer)?;
    drop((request_lock, reg_lock));
    Ok(view(&r, &reg, daemon::notify_agent(&id)))
}

pub fn execute(op: &str, m: &ArgMatches, interactive: bool) -> Result<Value> {
    match op {
        "agent.register" | "agent.unregister" => {
            directory::registration(m, op == "agent.register", interactive)
        }
        "agent.find" => directory::find(m),
        "agent.inbox" => {
            let b = caller()?;
            let reg = Registry::load()?;
            let ready = daemon::listening();
            let mut rows = Vec::new();
            for item in records()? {
                let Ok(record) = item else { continue };
                if participant(Some(&b), &record) {
                    rows.push(view(&record, &reg, ready));
                }
            }
            rows.sort_by_key(|r| std::cmp::Reverse(r["issued_at"].as_u64()));
            page(m, rows)
        }
        "agent.ask" | "agent.tell" => {
            let request = Send {
                binding: caller()?,
                id: value(m, "request-id")
                    .as_deref()
                    .map(parse)
                    .transpose()?
                    .unwrap_or_else(uuid),
                team: value(m, "team")
                    .as_deref()
                    .map(|s| workspace::connection(Some(s)))
                    .transpose()?,
                kind: op[6..].to_owned(),
                target: value(m, "target").unwrap(),
                text: text(m)?,
            };
            let r = request.save()?;
            Ok(view(&r, &Registry::load()?, daemon::notify_agent(r.id())))
        }
        _ => existing(op, m, interactive),
    }
}
