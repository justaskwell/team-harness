//! Local invitations. Every question uses the same immutable route and delivery
//! worker as an explicit ask. Discovery alone never chooses a destination.
mod state;
use super::{
    Binding, Record, Registry, Send, TTL_SECS, denied, directory, lock, now, parse, stage, stale,
    store, uuid, value,
};
use crate::{Error, Result, daemon};
use clap::ArgMatches;
use serde_json::{Value, json};
use state::{Batch, Options, Selection, Target};
pub(super) use state::{Pin, Slot};
use std::collections::BTreeSet;
use store::Peer;

const DESKTOPS: [&str; 3] = ["chatgpt", "gemini", "claude"];
fn check_desktop(s: &str) -> Result<()> {
    if DESKTOPS.contains(&s) {
        Ok(())
    } else {
        Err(Error::input(
            "INVALID_DESKTOP",
            "Choose chatgpt, gemini or claude. Use --task with multiple desktops.",
        ))
    }
}
fn conflict() -> Error {
    Error::new(
        4,
        "REQUEST_ID_CONFLICT",
        "This request ID is bound to different inputs.",
    )
}
fn required() -> Error {
    Error::new(
        4,
        "AGENT_BINDING_REQUIRED",
        "Use th agent invite for this desktop or select an explicit peer ID.",
    )
}
pub(super) fn bound_ids(reg: &Registry, me: &Peer) -> Result<BTreeSet<String>> {
    let owner = Pin::of(me);
    let mut ids = BTreeSet::new();
    for desktop in DESKTOPS {
        if let Some(p) = owner.slot(desktop)?.chosen
            && p.live(reg).is_ok()
        {
            ids.insert(p.id);
        }
    }
    Ok(ids)
}

pub(super) fn reserved(id: &str) -> Result<bool> {
    Ok(Batch::load(id)?.is_some())
}

// A named desktop is not shorthand for a peer name. Resolve it only in
// the caller's private slot. Replays address the original saved exchange.
pub(super) fn send(
    m: &ArgMatches,
    kind: &str,
    b: Binding,
    recheck: impl FnOnce(&Binding) -> Result<()>,
) -> Result<Record> {
    let id = value(m, "request-id")
        .as_deref()
        .map(parse)
        .transpose()?
        .unwrap_or_else(uuid);
    let desktop = value(m, "desktop").ok_or_else(required)?;
    let reg = Registry::load()?;
    let owner = Pin::of(reg.caller(&b)?);
    let body = super::message_text(value(m, "target").ok_or_else(denied)?)?;
    if let Some(old) = Record::load(&id)? {
        if old.sender.as_ref() != Some(&b)
            || old.route.is_some()
            || old.exchange.sender.revision != owner.revision
            || old.recipient.as_ref().map(directory::desktop) != Some(desktop.as_str())
            || old.exchange.kind != kind
            || old.exchange.text != body
        {
            return Err(conflict());
        }
        return Ok(old);
    }
    let dest = owner.slot(&desktop)?.chosen.ok_or_else(required)?;
    dest.live(&reg)?;
    if desktop == "chatgpt" {
        super::host::verify_desktop_destination(
            &dest.binding.thread,
            &dest.binding.cwd,
            &dest.binding.account,
        )?;
    }
    let send = Send {
        invitation: None,
        id,
        kind: kind.to_owned(),
        text: body,
        target: dest.id.clone(),
        team: None,
        binding: b,
    };
    send.save_with(|binding| {
        let reg = Registry::load()?;
        owner.live(&reg)?;
        dest.live(&reg)?;
        if owner.slot(&desktop)?.chosen.as_ref() != Some(&dest) {
            return Err(stale());
        }
        recheck(binding)
    })
}

fn inputs(m: &ArgMatches) -> Result<(Vec<String>, Options, Option<String>)> {
    let mut hosts: Vec<_> = m
        .get_many::<String>("desktops")
        .ok_or_else(required)?
        .cloned()
        .collect();
    let mut task = value(m, "task");
    if hosts.len() == 2 && !DESKTOPS.contains(&hosts[1].as_str()) && task.is_none() {
        task = hosts.pop();
    }
    let mut seen = BTreeSet::new();
    for host in &hosts {
        check_desktop(host)?;
        if !seen.insert(host) {
            return Err(Error::input(
                "DUPLICATE_DESKTOP",
                "Invite each desktop once.",
            ));
        }
    }
    let peer = value(m, "peer").as_deref().map(parse).transpose()?;
    if peer.is_some() && hosts.len() != 1 {
        return Err(Error::input(
            "INVALID_TARGET",
            "Use --peer with a single desktop.",
        ));
    }
    let options = Options {
        mode: if m.get_flag("blind") {
            Selection::Blind
        } else if m.get_flag("new") {
            Selection::New
        } else if m.get_flag("existing") {
            Selection::Existing
        } else {
            Selection::Prefer
        },
        temporary: m.get_flag("temporary") || m.get_flag("blind"),
        peer,
    };
    Ok((hosts, options, task.map(super::message_text).transpose()?))
}

fn selected_peer(reg: &Registry, owner: &Pin, desktop: &str, id: &str) -> Result<Pin> {
    let peer = reg
        .peers
        .iter()
        .find(|p| p.profile.peer_id == id)
        .ok_or_else(required)?;
    if peer.profile.peer_id == owner.id
        || peer.binding.project != owner.binding.project
        || directory::desktop(&peer.binding) != desktop
        || !peer.binding.valid_address()
    {
        return Err(denied());
    }
    Ok(Pin::of(peer))
}

pub(super) fn run(m: &ArgMatches, b: &Binding, recheck: impl Fn() -> Result<()>) -> Result<Value> {
    let (hosts, options, task) = inputs(m)?;
    let id = value(m, "request-id")
        .as_deref()
        .map(parse)
        .transpose()?
        .unwrap_or_else(uuid);
    let dry = m.get_flag("dry-run");
    // Holding this lease serializes identical retries, never unrelated host RPCs.
    let _lease = (!dry).then(|| lock(&format!("invite-{id}"))).transpose()?;
    let reg = Registry::load()?;
    let me = reg.caller(b)?;
    let label = &me.profile.project;
    if let Some(project) = value(m, "project")
        && &project != label
        && std::fs::canonicalize(project).ok().as_ref() != Some(&b.project)
    {
        return Err(Error::input(
            "INVALID_TARGET",
            "The project must match this conversation's verified checkout.",
        ));
    }
    let source = Pin::of(me);
    if let Some(saved) = Batch::load(&id)? {
        if saved.source != source
            || saved.options != options
            || saved.task != task
            || !saved.targets.iter().map(|t| &t.desktop).eq(hosts.iter())
        {
            return Err(conflict());
        }
        return saved.view(dry);
    }
    let mut batch = Batch {
        id,
        source,
        label: label.clone(),
        options,
        task,
        issued: now(),
        cancelled: false,
        targets: hosts.into_iter().map(Target::new).collect(),
    };
    // Pin every destination before any target may be contacted.
    let registry_guard = (!dry).then(|| lock("registry")).transpose()?;
    let reg = Registry::load()?;
    batch.source.live(&reg)?;
    if Record::load(&batch.id)?.is_some() || Record::compacted(&batch.id)? {
        return Err(conflict());
    }
    for t in &mut batch.targets {
        let slot = batch.source.slot(&t.desktop)?;
        t.previous.clone_from(&slot.chosen);
        if batch.options.mode == Selection::Blind {
            t.blocker = Some("CONTEXT_ISOLATION_UNVERIFIED".into());
        } else if let Some(peer) = &batch.options.peer {
            t.peer = Some(selected_peer(&reg, &batch.source, &t.desktop, peer)?);
        } else if batch.options.mode != Selection::New && slot.chosen.is_some() {
            t.peer = slot.chosen;
        } else if batch.options.mode == Selection::Existing {
            t.blocker = Some("AGENT_BINDING_REQUIRED".into());
        } else if !batch.options.temporary
            && let Some(id) = slot.pending
        {
            t.blocker = Some("INVITATION_PENDING".into());
            t.pending = Some(id);
        }
    }
    if dry {
        return batch.view(true);
    }
    recheck()?;
    batch.save()?;
    drop(registry_guard);
    batch.advance(recheck)
}

mod activation;
mod receipt;
pub(super) use activation::join;
pub(super) use receipt::existing;

// The parent withdrawal is the admission fence, even after a crash between
// cancelling two children. Missing or malformed parent evidence fails closed.
pub(super) fn allows(id: &str, record: &Record) -> bool {
    let Ok(Some(batch)) = Batch::load(id) else {
        return false;
    };
    !batch.cancelled
        && record.route.is_none()
        && batch.targets.iter().any(|t| {
            t.selected
                && t.question == record.id()
                && record.sender.as_ref() == Some(&batch.source.binding)
                && t.peer.as_ref().is_some_and(|pin| {
                    record.recipient.as_ref() == Some(&pin.binding)
                        && pin.id == record.exchange.recipient.peer_id
                        && pin.revision == record.exchange.recipient.revision
                })
        })
}
