//! Attended decisions about interrupted work and unresolved worker shutdown.
use super::{
    caller, mailbox, owner,
    store::{self, Record, Registry, denied, lock, parse, stale},
    text, view,
};
use crate::{Error, Result, daemon};
use clap::ArgMatches;
use serde_json::Value;
use th_mailbox::Reply;

fn receipt_reference(message: &str) -> Result<String> {
    let reference = crate::runtime::prompt(message)?;
    if reference.len() > 256
        || reference.contains(char::is_control)
        || matches!(
            reference.to_lowercase().as_str(),
            "" | "yes" | "y" | "no" | "n"
        )
    {
        return Err(Error::input(
            "EVIDENCE_REQUIRED",
            "Verify the external receipt and supply a non-secret reference.",
        ));
    }
    Ok(reference)
}

// The original recipient can report a completed effect without ever
// authorizing another attempt at the question.
pub(super) fn committed_reply(
    m: &ArgMatches,
    attempt: &str,
    original: &Record,
    registry: &Registry,
    interactive: bool,
) -> Result<Value> {
    if !interactive
        || !registry.authorized(original)
        || original.exchange.kind != "ask"
        || original.answer.is_some()
        || original.response.is_some()
        || original.shutdown().is_some()
        || original.sending
        || original.committed_receipt.is_some()
    {
        return Err(denied());
    }
    let stopped = original.question.as_ref().ok_or_else(stale)?;
    if stopped.id != parse(attempt)?
        || stopped.stage != "stopped"
        || stopped.error.as_deref() != Some("AGENT_HOST_STOPPED")
        || !stopped.submitted
        || stopped.turn_id.is_none()
        || stopped.owner.is_some()
        || stopped.process_group.is_some()
    {
        return Err(stale());
    }
    drop(stopped.lease()?);
    if m.get_one::<String>("text").is_some_and(|s| s == "-") {
        return Err(Error::input(
            "INVALID_MESSAGE",
            "Provide the verified result as an argument.",
        ));
    }
    let answer = Reply {
        text: text(m)?,
        outcome: "answered".into(),
    };
    let reference = receipt_reference(
        "Enter the external receipt reference you verified shows the effect committed. Omit secrets. Leave blank to cancel.",
    )?;
    let e = &original.exchange;
    owner(
        interactive,
        &format!(
            "Return this existing result once, without retrying work. Request {}, stopped attempt {}, from {} ({}, {}) to {} ({}, {}). Receipt {:?}. Exact answer {:?}.",
            original.id(),
            stopped.id,
            e.recipient.name,
            e.recipient.project,
            e.recipient.revision,
            e.sender.name,
            e.sender.project,
            e.sender.revision,
            reference,
            answer.text
        ),
    )?;
    if Some(&caller()?) != original.recipient.as_ref() {
        return Err(denied());
    }
    if let Some(route) = &original.route
        && mailbox::check(&route.resolve()?, e, &route.device)? != *e
    {
        return Err(stale());
    }
    let lease = stopped.lease()?;
    let reg_lock = lock("registry")?;
    let record_lock = lock(original.id())?;
    let reg = Registry::load()?;
    let mut r = Record::get(original.id())?;
    if &r != original || &reg != registry || !reg.authorized(&r) {
        return Err(stale());
    }
    r.answer = Some(answer);
    r.committed_receipt = Some(reference);
    r.save()?;
    drop((record_lock, reg_lock, lease));
    Ok(view(&r, &reg, daemon::notify_agent(r.id())))
}

pub(super) fn retry_stopped(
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
            && (previous.submitted
                || previous.native_id.is_some()
                || !original
                    .endpoint(reply)
                    .is_some_and(|b| matches!(b.host, super::endpoint::Host::Claude(_))))
        || previous.error.as_deref() != Some("AGENT_HOST_STOPPED")
        || original.prior_attempts.len() >= 16
    {
        return Err(stale());
    }
    let reference = receipt_reference(
        "Enter the external receipt reference you verified shows no effect. Omit secrets. Leave blank to cancel.",
    )?;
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
pub(super) fn reconcile_shutdown(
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
    let _destination = target.lock_destination()?;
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
