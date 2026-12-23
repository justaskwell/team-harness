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
        };
        let r = Record {
            format: 1,
            issued,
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
    if r.withdrawn || r.exchange.cancelled {
        return "withdrawn";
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
    let a = r.attempt(r.answer.is_some());
    let state = stage(r);
    let problem = a
        .and_then(|x| x.error.as_deref())
        .or(r.transfer_error.as_deref());
    let next = match state {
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
    let remote=r.route.as_ref().map(|_|json!({"version":e.version,"stored":e.version>0,"received":e.received,"reply_saved":e.reply.is_some(),"reply_received":e.reply_received,"expires_at":e.expires_at,"withdrawn":e.cancelled,"withdrawal_pending":r.withdrawn&&!e.cancelled&&(e.version>0||r.sending)}));
    json!({"request_id":e.request_id,"kind":e.kind,"stage":state,"sender":public(&e.sender),"recipient":public(&e.recipient),
        "issued_at":r.issued,"text":e.text,"cancelled":r.withdrawn||e.cancelled,"reply":r.answer,"question_attempt":attempt(r.question.as_ref()),"reply_attempt":attempt(r.response.as_ref()),
        "prior_attempts":prior,"team":r.route.as_ref().map(|r|&r.connection),"remote":remote,"listener_ready":ready,"next_action":next,"current_input":false,"authorized":allowed,"blocker":problem})
}
fn participant(b: Option<&Binding>, r: &Record) -> bool {
    b.is_some_and(|v| r.sender.as_ref() == Some(v) || r.recipient.as_ref() == Some(v))
}
fn inspect(r: &Record, reg: &Registry, b: Option<&Binding>) -> Value {
    let mut row = view(r, reg, daemon::listening());
    let reply = r.answer.is_some();
    if let Some(b) = b
        && r.endpoint(reply) == Some(b)
        && let Some(attempt) = r.attempt(reply)
        && attempt.submitted
        && !attempt.stopped()
        && !matches!(
            attempt.error.as_deref(),
            Some("AGENT_HOST_STOPPED" | "AGENT_HOST_APPROVAL" | "AGENT_HOST_PAUSED")
        )
        && reg.authorized(r)
        && host::current(&b.thread, &b.cwd, &b.account, &attempt.id, &r.body(reply))
            .unwrap_or(false)
        && Record::get(r.id()).is_ok_and(|fresh| fresh == *r)
        && Registry::load().is_ok_and(|fresh| fresh.authorized(r))
    {
        row["current_input"] = json!(true);
    }
    row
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
            if !reg.authorized(r) || r.exchange.kind != "ask" {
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

fn existing(op: &str, m: &ArgMatches, interactive: bool) -> Result<Value> {
    let id = parse(m.get_one::<String>("id").unwrap())?;
    let b = caller().ok();
    let initial = Record::get(&id)?;
    let first = Registry::load()?;
    if op == "agent.recover"
        && let Some(attempt) = value(m, "retry-stopped")
    {
        return retry_stopped(&id, &attempt, &initial, &first, interactive);
    }
    let admitted = match op {
        "agent.reply" => b.is_some() && initial.recipient == b,
        "agent.cancel" => b.is_some() && initial.sender == b,
        _ => participant(b.as_ref(), &initial),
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
        return Ok(inspect(&initial, &first, b.as_ref()));
    }
    if op == "agent.reply"
        && initial.answer.is_none()
        && let Some(ref b) = b
        && let Some(a) = &initial.question
        && a.submitted
        && a.stage != "completed"
        && (a.stopped()
            || !host::current(&b.thread, &b.cwd, &b.account, &a.id, &initial.body(false))?)
    {
        return Err(denied());
    }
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
                let record = item?;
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
