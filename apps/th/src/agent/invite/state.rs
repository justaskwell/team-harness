//! Private local state. A preference is never an exchange address or a grant.
//! The invitation precedes every side effect. A ticket names only one target.
use super::{
    BTreeSet, Binding, Peer, Record, Registry, Result, TTL_SECS, check_desktop, conflict, denied,
    directory, now, parse, stale, store, uuid,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub(in crate::agent) struct Pin {
    pub id: String,
    pub revision: String,
    pub binding: Binding,
}

impl Pin {
    pub fn of(p: &Peer) -> Self {
        Self {
            id: p.profile.peer_id.clone(),
            revision: p.profile.revision.clone(),
            binding: p.binding.clone(),
        }
    }
    pub fn live<'a>(&self, reg: &'a Registry) -> Result<&'a Peer> {
        let p = reg.caller(&self.binding).map_err(|_| stale())?;
        if p.profile.peer_id != self.id
            || p.profile.revision != self.revision
            || !self.binding.valid_address()
        {
            return Err(stale());
        }
        Ok(p)
    }
    fn path(&self, desktop: &str, create: bool) -> Result<PathBuf> {
        check_desktop(desktop)?;
        Ok(store::child("bindings", create)?.join(format!(
            "{}-{}-{desktop}.json",
            parse(&self.id)?,
            parse(&self.revision)?
        )))
    }
    pub fn slot(&self, desktop: &str) -> Result<Slot> {
        let slot: Slot = store::read(&self.path(desktop, false)?)?.unwrap_or_default();
        if let Some(peer) = &slot.chosen
            && (peer.binding.project != self.binding.project
                || directory::desktop(&peer.binding) != desktop
                || peer.id == self.id)
        {
            return Err(stale());
        }
        Ok(slot)
    }
    // All writers hold the registry lock. A different initiator revision has its own slots.
    pub fn save_slot(&self, desktop: &str, slot: &Slot) -> Result<()> {
        store::write(&self.path(desktop, true)?, slot)
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::agent) struct Slot {
    pub chosen: Option<Pin>,
    pub pending: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    pub mode: Selection,
    pub temporary: bool,
    pub peer: Option<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Selection {
    Prefer,
    New,
    Existing,
    Blind,
}
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Activation {
    Unstarted,
    Attended,
    Launched,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub desktop: String,
    pub ticket: String,
    pub question: String,
    pub peer: Option<Pin>,
    pub previous: Option<Pin>,
    pub activation: Activation,
    pub client: Option<[u8; 32]>,
    pub joined: bool,
    pub selected: bool,
    pub anchor: Option<Binding>,
    pub account: Option<String>,
    pub thread: Option<String>,
    pub blocker: Option<String>,
    pub pending: Option<String>,
}
impl Target {
    pub fn new(desktop: String) -> Self {
        Self {
            desktop,
            ticket: uuid(),
            question: uuid(),
            peer: None,
            previous: None,
            activation: Activation::Unstarted,
            client: None,
            joined: false,
            selected: false,
            anchor: None,
            account: None,
            thread: None,
            blocker: None,
            pending: None,
        }
    }
    pub fn name(&self) -> String {
        format!("{}-{}", self.desktop, &self.question[..8])
    }
    pub fn record(&self, batch: &Batch) -> Result<Option<Record>> {
        let Some(record) = Record::load(&self.question)? else {
            return Ok(None);
        };
        let target = self.peer.as_ref().ok_or_else(stale)?;
        if record.invitation.as_ref() != Some(&batch.id)
            || record.sender.as_ref() != Some(&batch.source.binding)
            || record.recipient.as_ref() != Some(&target.binding)
            || record.exchange.sender.peer_id != batch.source.id
            || record.exchange.sender.revision != batch.source.revision
            || record.exchange.recipient.peer_id != target.id
            || record.exchange.recipient.revision != target.revision
            || record.route.is_some()
            || record.exchange.kind != "ask"
            || Some(&record.exchange.text) != batch.task.as_ref()
        {
            return Err(conflict());
        }
        Ok(Some(record))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Batch {
    pub id: String,
    pub source: Pin,
    pub label: String,
    pub options: Options,
    pub task: Option<String>,
    pub issued: u64,
    pub cancelled: bool,
    pub targets: Vec<Target>,
}

impl Batch {
    fn path(id: &str, create: bool) -> Result<PathBuf> {
        Ok(store::child("invitations", create)?.join(format!("{}.json", parse(id)?)))
    }
    pub fn load(id: &str) -> Result<Option<Self>> {
        let batch = store::read::<Self>(&Self::path(id, false)?)?;
        if let Some(b) = &batch {
            let mut hosts = BTreeSet::new();
            if b.id != id || b.targets.is_empty() || !b.source.binding.valid_address() {
                return Err(stale());
            }
            for t in &b.targets {
                check_desktop(&t.desktop)?;
                if !hosts.insert(&t.desktop)
                    || parse(&t.question)? != t.question
                    || parse(&t.ticket)? != t.ticket
                    || t.peer.as_ref().is_some_and(|p| {
                        p.binding.project != b.source.binding.project
                            || directory::desktop(&p.binding) != t.desktop
                            || p.id == b.source.id
                    })
                {
                    return Err(stale());
                }
            }
        }
        Ok(batch)
    }
    pub fn save(&self) -> Result<()> {
        store::write(&Self::path(&self.id, true)?, self)
    }
    pub fn expired(&self) -> bool {
        now() >= self.issued.saturating_add(TTL_SECS)
    }
    pub fn accept_ticket(&self, i: usize) -> Result<()> {
        store::write(
            &store::child("tickets", true)?.join(&self.targets[i].ticket),
            &self.id,
        )
    }
    pub fn by_ticket(ticket: &str) -> Result<String> {
        let id: String = store::read(&store::child("tickets", false)?.join(parse(ticket)?))?
            .ok_or_else(denied)?;
        parse(&id)
    }
}
