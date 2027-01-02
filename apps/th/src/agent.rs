//! One local directory, explicit team enrollments and immutable routes.
mod ancestry;
mod autopilot;
mod capabilities;
mod claude;
pub(crate) use claude::metadata as claude_metadata;
mod delivery;
mod directory;
mod endpoint;
mod gemini;
mod host;
pub(crate) use host::managed;
mod invite;
mod job_reader;
pub(crate) use job_reader::validate_reader;
mod listener;
mod mailbox;
mod mcp;
mod polling;
mod recovery;
mod store;
mod zed;
use crate::{Error, Result, daemon, page, workspace};
use clap::ArgMatches;
pub use delivery::worker;
use directory::{owner, public, selected, value};
use endpoint::{InputProof, Reader, caller};
pub use listener::Listener;
use mailbox::{MAX_TEXT, TTL_SECS};
use recovery::{committed_reply, reconcile_shutdown, retry_stopped};
use serde_json::{Value, json};
use std::io::Read;
pub(crate) use store::compact_message;
use store::{Binding, Record, Registry, Route, denied, lock, now, parse, records, stale, uuid};
use th_mailbox::{Exchange, Profile, Reply};

// The peer server is opt-in. Both diagnostic transports stay unprivileged.
pub(crate) fn agent_stdio(op: &str, m: &ArgMatches) -> Option<Result<()>> {
    // A blocked transport must not open stdin or emit a protocol frame.
    // Use the ordinary command path below to report the scoped refusal.
    if crate::cli::quiet_blocked(op, m) {
        return None;
    }
    let endpoint = match op {
        "agent.peer-stdio" => {
            if m.get_flag("json") || m.get_one::<String>("workspace").is_some() {
                return Some(Err(Error::input(
                    "ARGUMENT_CONFLICT",
                    "Use agent peer-stdio without --json or --workspace.",
                )));
            }
            mcp::Endpoint::Peer
        }
        "agent.capabilities" if m.get_flag("mcp-stdio") => mcp::Endpoint::Discovery,
        "agent.probe" if m.get_flag("channel-stdio") => mcp::Endpoint::channel(),
        _ => return None,
    };
    Some(
        mcp::serve(std::io::stdin().lock(), std::io::stdout().lock(), endpoint).map_err(Into::into),
    )
}

pub fn readiness(op: &str) -> Result<()> {
    if op == "agent.handoff" {
        return claude::handoff::readiness();
    }
    if matches!(op, "agent.capabilities" | "agent.probe") {
        return Ok(());
    }
    if matches!(op, "agent.list" | "agent.find") {
        return Registry::load().map(|_| ());
    }
    ancestry::source()?;
    let reg = Registry::load()?;
    let binding = caller()?;
    if op != "agent.register" {
        reg.caller(&binding)?;
    }
    Ok(())
}

fn text(m: &ArgMatches) -> Result<String> {
    message_text(value(m, "text").unwrap_or_default())
}
fn message_text(mut s: String) -> Result<String> {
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
    invitation: Option<String>,
    id: String,
    kind: String,
    text: String,
    target: String,
    team: Option<workspace::TeamConnection>,
    binding: Binding,
}
impl Send {
    fn retry(&self, run: Option<&str>) -> Result<Option<Record>> {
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
            && r.autopilot.as_deref() == run
            && r.sender.as_ref() == Some(&self.binding)
            && r.exchange.text == self.text
            && r.exchange.kind == self.kind
            && (r.target == self.target
                || r.target.eq_ignore_ascii_case(&r.exchange.recipient.peer_id)
                    && self
                        .target
                        .eq_ignore_ascii_case(&r.exchange.recipient.peer_id))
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
        self.save_with(|_| Ok(()))
    }
    fn save_with(self, recheck: impl FnOnce(&Binding) -> Result<()>) -> Result<Record> {
        self.save_scoped(None, recheck, || Ok(()))
    }
    fn save_scoped(
        self,
        run: Option<String>,
        recheck: impl FnOnce(&Binding) -> Result<()>,
        refresh: impl Fn() -> Result<()>,
    ) -> Result<Record> {
        let before = Registry::load()?;
        let peer = before.caller(&self.binding)?;
        if let Some(r) = self.retry(run.as_deref())? {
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
            target.preflight(&self.binding, route.is_some())?;
        }
        let (_reg, _guard) = if run.is_some() && !self.binding.project_mcp() {
            // The destination preflight may outlive the source turn. Refresh
            // without either lock, then recheck the source record at commit.
            refresh()?;
            store::send_after_proof(&self.id, refresh)?
        } else {
            (lock("registry")?, lock(&self.id)?)
        };
        if let Some(r) = self.retry(run.as_deref())? {
            return Ok(r);
        }
        if invite::reserved(&self.id)? {
            return Err(Error::new(
                4,
                "REQUEST_ID_CONFLICT",
                "This ID belongs to an invitation.",
            ));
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
            autopilot: run,
            invitation: self.invitation,
            format: store::FORMAT,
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
            committed_receipt: None,
            transfer_error: None,
            sending: false,
        };
        let live = Registry::load()?;
        if !live.authorized(&r) || live.peers != before.peers {
            return Err(stale());
        }
        recheck(r.sender.as_ref().ok_or_else(denied)?)?;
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
        // A worker that lost the add response may already have queued
        // the message. Keep its original transport error in the attempt.
        if a.error.as_deref() == Some("AGENT_OUTCOME_UNCERTAIN")
            || a.stage == "submitting" && a.owner.is_none() && a.submitted
        {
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
    let to_window = r
        .endpoint(r.answer.is_some())
        .is_some_and(Binding::uses_window);
    let permission_hint;
    let next: &str = match state {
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
        "completed_without_reply"
            if r.recipient
                .as_ref()
                .is_some_and(Binding::requires_live_turn) =>
        {
            "A desktop reply requires the original active turn. Verify any effects before asking again."
        }
        "completed_without_reply" => {
            "The original recipient can still reply. Check results before repeating any work."
        }
        "reply_delivered" | "delivered" => "Verify the result against the current goal.",
        _ if !allowed => "Check the original registrations, account and team access.",
        _ if !ready => "Delivery is paused. Use th daemon start when ready.",
        _ if to_window && problem == Some("AGENT_HOST_PERMISSION_REQUIRED") => {
            let recovery = if a.is_some_and(|attempt| attempt.submitted) {
                "Delivery may have occurred. Inspect the original desktop conversation and any effects. Do not resend."
            } else {
                "After restoring access, use th agent recover with this request ID."
            };
            permission_hint = format!(
                "Check th daemon status and macOS Accessibility for the current th executable. \
                 If access is already enabled after an upgrade, macOS may still identify the previous process. \
                 Use th daemon restart only when idle and authorized. {recovery}"
            );
            &permission_hint
        }
        _ if to_window && a.is_some_and(store::Attempt::observation_deferred) => {
            "The background window check was deferred. The daemon checks the same attempt without resending. Verify current_input in the original turn before acting."
        }
        _ if to_window && problem == Some("AGENT_HOST_PAUSED") => {
            "Delivery is waiting for an available desktop. Preserve drafts and check pending decisions. Submitted attempts are only inspected."
        }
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
// A background observer can acquire or release its lease while Gemini
// proves the exact current notification. A scheduling change is not a new
// input. Every other receipt field, participant and grant must still match.
fn normalize_observer(binding: &Binding, original: &store::Attempt, fresh: &mut store::Attempt) {
    if fresh.updated < original.updated {
        return;
    }
    fresh.updated = original.updated;
    if binding.uses_window()
        && original.submitted
        && fresh.submitted
        && binding.accepts_turn(original)
        && binding.accepts_turn(fresh)
    {
        fresh.owner = original.owner;
        fresh.process_group = original.process_group;
        fresh.error.clone_from(&original.error);
    }
}

// A queue consumer can pin the first native turn while a foreground
// reader is verifying the exact same input. Never infer this ID from the
// receipt itself or accept a replacement of an already observed turn.
fn first_turn(original: &store::Attempt, fresh: &store::Attempt, proof: &InputProof) -> bool {
    original.stage == "queued"
        && original.submitted
        && fresh.submitted
        && original.id == fresh.id
        && original.native_id.is_some()
        && original.native_id == fresh.native_id
        && original.turn_id.is_none()
        && proof.turn().is_some()
        && fresh.turn_id.as_deref() == proof.turn()
        && matches!(fresh.stage.as_str(), "running" | "completed")
        && fresh.error.is_none()
        && !fresh.stalled()
        && fresh.updated >= original.updated
}

// Inspect the real owner and process group before comparing snapshots.
// Restoring the old owner first could hide a crash or invent a lost lease.
fn same_input_record(
    r: &Record,
    fresh: &Record,
    reply: bool,
    b: &Binding,
    proof: Option<&InputProof>,
) -> bool {
    if fresh.shutdown().is_some() {
        return false;
    }
    let mut comparable = fresh.clone();
    if let (Some(original), Some(next)) = (r.attempt(reply), comparable.slot(reply)) {
        if next.stage == "running" && proof.is_some_and(|p| first_turn(original, next, p)) {
            // Only observation fields may have advanced. Keep the retry
            // flag and any other change visible to the full comparison.
            next.stage.clone_from(&original.stage);
            next.turn_id = None;
            next.owner = original.owner;
            next.process_group = original.process_group;
            next.observation = original.observation;
        }
        normalize_observer(b, original, next);
    }
    comparable == *r
}

fn inspect(r: &Record, reg: &Registry, caller: Option<(Binding, Reader)>) -> Result<Value> {
    let reply = r.answer.is_some();
    if let Some((b, mut reader)) = caller
        && r.endpoint(reply) == Some(&b)
        && let Some(attempt) = r.attempt(reply)
        && r.shutdown().is_none()
        && attempt.submitted
        && b.accepts_turn(attempt)
        && !attempt.stopped()
        && !attempt.stalled()
        && !matches!(
            attempt.error.as_deref(),
            Some("AGENT_HOST_STOPPED" | "AGENT_HOST_APPROVAL" | "AGENT_HOST_PAUSED")
        )
        && reg.authorized(r)
    {
        let current = reader.verify_input(&attempt.id, &r.body(reply), attempt.turn_id.as_deref());
        let fresh = Record::get(r.id())?;
        if fresh.sender != r.sender
            || fresh.recipient != r.recipient
            || fresh.route != r.route
            || !fresh.exchange.same_request(&r.exchange)
        {
            return Err(stale());
        }
        let latest = Registry::load()?;
        let mut row = view(&fresh, &latest, daemon::listening());
        if row["authorized"] == true
            && row["stage"] != "shutdown_uncertain"
            && same_input_record(r, &fresh, reply, &b, current.as_ref().ok())
        {
            match current {
                Ok(proof) => row["current_input"] = json!(proof.matched()),
                Err(error) if row["blocker"].is_null() => {
                    row["blocker"] = json!(error.code);
                    row["next_action"] =
                        json!("Check the original desktop session and inspect status again.");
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
                || r.answer.is_none()
                    && r.recipient.as_ref().is_some_and(|b| {
                        b.requires_live_turn()
                            && !r
                                .question
                                .as_ref()
                                .is_some_and(|a| a.submitted && b.accepts_turn(a))
                    })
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
// Only an attended non-reply command can fall back to owner approval.
// Preserve the verification failure for an unattended caller.
fn receipt_caller(allow_owner: bool) -> Result<Option<(Binding, Reader)>> {
    match endpoint::caller_with_reader() {
        Ok(binding) => Ok(Some(binding)),
        Err(_) if allow_owner => Ok(None),
        Err(error) => Err(error),
    }
}

// A heartbeat may advance during host verification, but a replacement
// turn or a new submission needs its own verification.
fn reply_evidence(a: &store::Attempt) -> (&str, Option<&str>, bool) {
    (&a.id, a.turn_id.as_deref(), a.submitted)
}

fn same_reply_target(original: &Record, fresh: &Record, proof: &InputProof) -> bool {
    (original.question.as_ref().map(reply_evidence) == fresh.question.as_ref().map(reply_evidence)
        || original
            .question
            .as_ref()
            .zip(fresh.question.as_ref())
            .is_some_and(|(a, b)| first_turn(a, b, proof)))
        && original.sender == fresh.sender
        && original.recipient == fresh.recipient
        && original.route == fresh.route
        && original.exchange.same_request(&fresh.exchange)
}

fn verify_reply(
    first: &Registry,
    initial: &Record,
    verified: &mut (Binding, Reader),
) -> Result<InputProof> {
    if !first.authorized(initial) {
        return Err(denied());
    }
    let (b, reader) = verified;
    if b.requires_live_turn()
        && initial.answer.is_none()
        && !initial
            .question
            .as_ref()
            .is_some_and(|a| a.submitted && b.accepts_turn(a))
    {
        return Err(denied());
    }
    if initial.answer.is_none()
        && let Some(a) = &initial.question
        && a.submitted
        && a.stage != "completed"
    {
        if a.stopped() || a.stalled() {
            return Err(denied());
        }
        let proof = reader.reply_proof(
            &host::Delivery {
                thread: &b.thread,
                cwd: &b.cwd,
                account: &b.account,
                attempt: &a.id,
                body: &initial.body(false),
                submitted: true,
            },
            a.turn_id.as_deref(),
        )?;
        return proof.matched().then_some(proof).ok_or_else(denied);
    }
    Ok(InputProof::Matched)
}

fn existing(op: &str, m: &ArgMatches, interactive: bool) -> Result<Value> {
    let verified = receipt_caller(interactive && op != "agent.reply")?;
    let id = parse(m.get_one::<String>("id").ok_or_else(denied)?)?;
    if invite::reserved(&id)? {
        if op == "agent.recover" && value(m, "retry-stopped").is_some() {
            return Err(denied());
        }
        return invite::existing(op, &id, verified.as_ref().map(|v| &v.0), || Ok(()));
    }
    existing_with(op, m, interactive, verified, || Ok(()))
}

fn existing_with(
    op: &str,
    m: &ArgMatches,
    interactive: bool,
    mut verified: Option<(Binding, Reader)>,
    recheck: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    let id = parse(m.get_one::<String>("id").unwrap())?;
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
    if op == "agent.reply"
        && let Some(attempt) = value(m, "committed-attempt")
    {
        drop(verified);
        return committed_reply(m, &attempt, &initial, &first, interactive);
    }
    if op == "agent.status" {
        if !admitted && (Record::get(&id)? != initial || Registry::load()? != first) {
            return Err(stale());
        }
        let result = inspect(&initial, &first, verified)?;
        recheck()?;
        return Ok(result);
    }
    let mut proof = InputProof::Missing;
    let answer = if op == "agent.reply" {
        // Read possibly slow stdin before checking the live turn.
        let text = text(m)?;
        proof = verify_reply(&first, &initial, verified.as_mut().ok_or_else(denied)?)?;
        Some(Reply {
            text,
            outcome: value(m, "outcome").unwrap(),
        })
    } else {
        None
    };
    // A background observation can finish just as the live check returns.
    // Drain that writer once, discard the proof and verify the same input
    // again. No waiting for a writer after the final native check.
    let (reg_lock, request_lock) =
        if answer.is_some() && verified.as_ref().is_some_and(|v| v.0.uses_window()) {
            store::reply_guards(&id, || {
                let fresh = Record::get(&id)?;
                if !same_reply_target(&initial, &fresh, &proof) || fresh.answer != initial.answer {
                    return Err(stale());
                }
                verify_reply(
                    &Registry::load()?,
                    &fresh,
                    verified.as_mut().ok_or_else(denied)?,
                )
                .map(drop)
            })?
        } else {
            (lock("registry")?, lock(&id)?)
        };
    let reg = Registry::load()?;
    let mut r = Record::get(&id)?;
    if (!admitted && (r != initial || reg != first))
        || op == "agent.reply" && !same_reply_target(&initial, &r, &proof)
        || r.sender != initial.sender
        || r.recipient != initial.recipient
    {
        return Err(stale());
    }
    if op == "agent.reply"
        && let Some(v) = verified.as_mut()
        && v.0.project_mcp()
    {
        verify_reply(&reg, &r, v)?;
    }
    recheck()?;
    modify(op, &mut r, &reg, answer)?;
    drop((request_lock, reg_lock));
    Ok(view(&r, &reg, daemon::notify_agent(&id)))
}

// Body access is exclusive to a verified current status call, even on retries.
fn peer_receipt(view: &Value) -> Value {
    json!({"request_id":view["request_id"],"stage":view["stage"],"listener_ready":view["listener_ready"],"blocker":view["blocker"]})
}
#[test]
fn peer_mutations_never_reveal_a_previous_exchange() {
    let v = peer_receipt(
        &json!({"text":"private", "reply":"private", "request_id":"id", "stage":"withdrawn"}),
    );
    assert_eq!(v["stage"], "withdrawn");
    assert_eq!(v["request_id"], "id");
    assert!(!v.to_string().contains("private"));
}

fn peer_command(verb: &str, args: &[&str], arguments: &Value) -> Result<Value> {
    if verb == "job" && args.is_empty() {
        return job_reader::read(arguments);
    }
    let cmd = peer_args(verb, args)?;
    let (op, m) = crate::cli::leaf(&cmd);
    let b = claude::metadata::caller()?;
    let call = claude::inbox::check_tool(&b, verb, arguments, None)?;
    let recheck = |caller: &Binding| {
        claude::inbox::check_tool(caller, verb, arguments, Some(&call))?;
        Ok(())
    };
    match verb {
        "autopilot" => autopilot::run(
            &b,
            arguments["input"].clone(),
            call.peer_request.as_deref(),
            call.direct.as_ref(),
            || recheck(&b),
            || Ok(()),
        ),
        "register" if value(m, "invitation").is_some() => {
            invite::join(&value(m, "invitation").ok_or_else(denied)?, &b, || {
                recheck(&b)
            })
        }
        "invite" => invite::run(m, &b, || recheck(&b)),
        "recover" | "cancel" | "status"
            if invite::reserved(&parse(&value(m, "id").ok_or_else(denied)?)?)? =>
        {
            invite::existing(
                &op,
                &parse(&value(m, "id").ok_or_else(denied)?)?,
                Some(&b),
                || recheck(&b),
            )
        }
        "ask" if value(m, "desktop").is_some() => {
            let r = invite::send(m, "ask", b, recheck)?;
            Ok(peer_receipt(&view(
                &r,
                &Registry::load()?,
                daemon::notify_agent(r.id()),
            )))
        }
        "register" | "unregister" => directory::registration_with(
            m,
            verb == "register",
            false,
            || Ok(b.clone()),
            || recheck(&b),
        ),
        "find" => {
            let rows = directory::find_with(m, &b)?;
            recheck(&b)?;
            Ok(rows)
        }
        "ask" => {
            let r = Send {
                invitation: None,
                binding: b,
                id: parse(&value(m, "request-id").ok_or_else(denied)?)?,
                kind: "ask".into(),
                target: value(m, "target").ok_or_else(denied)?,
                text: text(m)?,
                team: value(m, "team")
                    .as_deref()
                    .map(directory::named_connection)
                    .transpose()?,
            }
            .save_with(recheck)?;
            Ok(peer_receipt(&view(
                &r,
                &Registry::load()?,
                daemon::notify_agent(r.id()),
            )))
        }
        "reply" | "status" => {
            let result = existing_with(
                &op,
                m,
                false,
                Some((b.clone(), Reader::Claude(b.clone()))),
                || recheck(&b),
            )?;
            if verb == "status" && (result["authorized"] != true || result["current_input"] != true)
            {
                return Err(denied());
            }
            Ok(if verb == "status" {
                result
            } else {
                peer_receipt(&result)
            })
        }
        _ => Err(denied()),
    }
}

pub fn execute(op: &str, m: &ArgMatches, interactive: bool) -> Result<Value> {
    if crate::cli::quiet_blocked(op, m) {
        return Err(Error::new(4, crate::cli::QUIET_UNAVAILABLE,
            "This operation cannot guarantee a quiet desktop. Use th agent --quiet capabilities or a local list or find without --bound or --team. Keep the restriction until interaction is authorized.")
            .data(json!({"operation":op,"started":false})));
    }
    if op == "agent.capabilities" {
        return Ok(capabilities::report());
    }
    if op == "agent.handoff" {
        if m.get_flag("open") && !interactive {
            return Err(Error::new(
                4,
                "CLAUDE_HANDOFF_TERMINAL_REQUIRED",
                "Open from an interactive terminal without --json, --non-interactive or redirected input or output. Use --verify --json to inspect.",
            ));
        }
        return claude::handoff::execute(m);
    }
    if op == "agent.probe" {
        if let Some(bundle) = m.get_one::<String>("bundle") {
            if value(m, "desktop").as_deref() != Some("zed") {
                return Err(Error::input("INVALID_TARGET", "Use --bundle only for Zed."));
            }
            return zed::probe(std::path::Path::new(bundle));
        }
        let thread = m
            .get_one::<String>("conversation")
            .ok_or_else(|| Error::input("INVALID_TARGET", "Specify a Claude Chat conversation."))?;
        return claude::probe(thread);
    }
    if matches!(op, "agent.list" | "agent.find") {
        return directory::find(m);
    }
    let interactive = ancestry::source()?.allow_prompt(op, interactive);
    match op {
        "agent.autopilot" => {
            let input = crate::cli::autopilot_input()?;
            let (b, origin) = endpoint::AutopilotOrigin::read()?;
            autopilot::run(
                &b,
                input,
                origin.request(),
                origin.direct(),
                || origin.check(&b),
                || origin.refresh(&b),
            )
        }
        "agent.invite" => invite::run(m, &caller()?, || Ok(())),
        "agent.register" if value(m, "invitation").is_some() => invite::join(
            &value(m, "invitation").ok_or_else(denied)?,
            &caller()?,
            || Ok(()),
        ),
        "agent.register" | "agent.unregister" => {
            directory::registration(m, op == "agent.register", interactive)
        }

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
            if value(m, "desktop").is_some() {
                let r = invite::send(m, &op[6..], caller()?, |_| Ok(()))?;
                return Ok(view(&r, &Registry::load()?, daemon::notify_agent(r.id())));
            }
            let request = Send {
                invitation: None,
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

fn peer_args(verb: &str, args: &[&str]) -> Result<ArgMatches> {
    if !matches!(
        verb,
        "autopilot"
            | "register"
            | "unregister"
            | "find"
            | "ask"
            | "status"
            | "reply"
            | "invite"
            | "recover"
            | "cancel"
    ) {
        return Err(denied());
    }
    let words = ["th", "agent", verb]
        .into_iter()
        .chain(args.iter().copied());
    let cmd = crate::cli::cli()
        .try_get_matches_from(words)
        .map_err(|_| denied())?;
    let (op, m) = crate::cli::leaf(&cmd);
    if op != format!("agent.{verb}")
        || m.get_flag("json")
        || m.get_one::<String>("workspace").is_some()
    {
        return Err(denied());
    }
    Ok(cmd)
}
