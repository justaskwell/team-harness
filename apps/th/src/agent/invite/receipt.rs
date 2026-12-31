use super::{
    Batch, Binding, Record, Registry, Result, Target, Value, daemon, denied, json, lock, stage,
    stale, state::Activation,
};

impl Batch {
    fn row(&self, t: &Target, dry: bool, reg: &Registry) -> Result<Value> {
        let peer = t.peer.as_ref();
        let live = peer.and_then(|p| p.live(reg).ok());
        let child = if dry { None } else { t.record(self)? };
        let submitted = child.is_some();
        let withdrawing = self.cancelled && child.as_ref().is_some_and(|r| !r.withdrawn);
        let saved = child.as_ref().map(stage);
        let expired = self.expired();
        let active = !self.cancelled && !expired && self.source.live(reg).is_ok();
        let blocker = if self.cancelled {
            Some("CANCELLED")
        } else if expired {
            Some("INVITATION_EXPIRED")
        } else if !active || peer.is_some() && live.is_none() {
            Some("AGENT_CHANGED")
        } else if submitted {
            None
        } else {
            t.blocker.as_deref()
        };
        let can_join = active
            && t.activation == Activation::Attended
            && !dry
            && peer.is_none()
            && t.pending.is_none()
            && Batch::by_ticket(&t.ticket).is_ok_and(|id| id == self.id)
            && blocker.is_none();
        let (state, next) = if withdrawing {
            (
                "withdrawal_pending",
                "New dispatch is blocked. Recover the invitation to finish saving the withdrawal.",
            )
        } else if self.cancelled {
            (
                "cancelled",
                "Check child receipts for already submitted work. Registrations are separate.",
            )
        } else if expired {
            (
                "expired",
                "Check earlier actions. Do not replay this invitation.",
            )
        } else if let Some(s) = saved {
            (
                s,
                "Inspect the question by its request ID for evidence, input and reply.",
            )
        } else if let Some(code) = blocker {
            blocked(code)
        } else if dry {
            if peer.is_some() {
                (
                    "would_verify",
                    "Verify the selected registration before use.",
                )
            } else {
                (
                    "would_activate",
                    "A new desktop conversation and local registration are required.",
                )
            }
        } else if t.selected && self.task.is_none() {
            ("bound", "Use the peer ID to contact this registration.")
        } else if peer.is_some() {
            (
                "registered",
                "Use th agent recover with the invitation ID in the initiating conversation.",
            )
        } else if t.activation == Activation::Launched {
            (
                "awaiting_registration",
                "Check the original new Gemini root. Never repeat the launch.",
            )
        } else if can_join && t.desktop == "claude" {
            (
                "awaiting_registration",
                "Open a new local Claude Code conversation in this checkout. Approve th_peer_register with the invitation value only. Then recover from the initiator.",
            )
        } else if can_join {
            (
                "awaiting_registration",
                "Open a fresh conversation in this checkout. Use the activation command in the first prompt with the same th and HOME. Then recover from the initiator.",
            )
        } else {
            (
                "pending",
                "Resume the saved invitation from the initiating conversation.",
            )
        };
        let activation = can_join.then(|| activation_command(t)).transpose()?;
        Ok(
            json!({"activation":activation,"desktop":t.desktop,"stage":state,"peer_id":peer.map(|p|&p.id),
            "name":live.map(|p|&p.profile.name),"registered":live.is_some(),
            "invitation":can_join.then_some(&t.ticket),"request_id":child.as_ref().map(Record::id),
            "pending_invitation":t.pending,"blocker":blocker,"next_action":next,
            "creation":if t.thread.is_some(){"confirmed"}else if t.activation==Activation::Launched{"attempted"}else if t.joined{"attended"}else{"none"},
            "delivery":saved,"reply_saved":child.as_ref().is_some_and(|r|r.answer.is_some())}),
        )
    }
    pub fn view(&self, dry: bool) -> Result<Value> {
        let reg = Registry::load()?;
        let rows = self
            .targets
            .iter()
            .map(|t| self.row(t, dry, &reg))
            .collect::<Result<Vec<_>>>()?;
        let stage = if dry {
            "preview"
        } else if rows.iter().any(|v| v["stage"] == "withdrawal_pending") {
            "withdrawal_pending"
        } else if self.cancelled {
            "cancelled"
        } else if self.expired() {
            "expired"
        } else if rows
            .iter()
            .all(|v| v["stage"] == "bound" || v["stage"] == "reply_delivered")
        {
            "complete"
        } else if rows.iter().all(|v| v["blocker"].is_string()) {
            "blocked"
        } else {
            "pending"
        };
        Ok(
            json!({"request_id":(!dry).then_some(&self.id),"kind":"invite","dry_run":dry,
            "project":self.label,"stage":stage,"cancelled":self.cancelled,"targets":rows,
            "next_action":"Follow each target's next action. Use the invitation ID to resume and each child request ID to inspect an answer."}),
        )
    }

    fn cancel(&mut self, recheck: &impl Fn() -> Result<()>) -> Result<Value> {
        {
            let _registry = lock("registry")?;
            recheck()?;
            self.cancelled = true;
            self.save()?;
        }
        for t in &self.targets {
            let guard = lock("registry")?;
            let reg = Registry::load()?;
            let mut slot = self.source.slot(&t.desktop)?;
            if slot.pending.as_ref() == Some(&self.id) {
                slot.pending = None;
                self.source.save_slot(&t.desktop, &slot)?;
            }
            let Ok(request) = lock(&t.question) else {
                continue;
            };
            if let Some(mut r) = t.record(self)? {
                super::super::modify("agent.cancel", &mut r, &reg, None)?;
                drop((request, guard));
                daemon::notify_agent(&t.question);
            }
        }
        self.view(false)
    }
}

pub(in crate::agent) fn existing(
    op: &str,
    id: &str,
    b: Option<&Binding>,
    recheck: impl Fn() -> Result<()>,
) -> Result<Value> {
    let b = b.ok_or_else(denied)?;
    let _guard = (op != "agent.status")
        .then(|| lock(&format!("invite-{id}")))
        .transpose()?;
    let mut batch = Batch::load(id)?.ok_or_else(stale)?;
    if &batch.source.binding != b {
        return Err(denied());
    }
    recheck()?;
    match op {
        "agent.status" => batch.view(false),
        "agent.recover" if batch.cancelled => batch.cancel(&recheck),
        "agent.recover" => batch.advance(recheck),
        "agent.cancel" => batch.cancel(&recheck),
        _ => Err(denied()),
    }
}

fn blocked(code: &str) -> (&'static str, &'static str) {
    match code {
        "INVITATION_PENDING" => (
            "blocked",
            "Inspect the earlier invitation before creating another conversation.",
        ),
        "AGENT_BINDING_REQUIRED" => (
            "blocked",
            "Choose an exact local peer or invite without --existing.",
        ),
        "CONTEXT_ISOLATION_UNVERIFIED" => (
            "blocked",
            "The desktop cannot attest isolated context. No conversation was opened.",
        ),
        "AGENT_CHANGED" => (
            "blocked",
            "Check the original registration and any withdrawal. Never redirect an existing question.",
        ),
        "AGENT_OUTCOME_UNCERTAIN" => (
            "uncertain",
            "Check the original desktop for the registration prompt. Do not create or send again.",
        ),
        _ => (
            "blocked",
            "Check the original host, account, pending approval and permissions before recovery.",
        ),
    }
}

fn activation_command(t: &Target) -> Result<String> {
    match t.desktop.as_str() {
        "gemini" => super::super::gemini::attended_notice(&t.ticket),
        "claude" => Ok(format!("th_peer_register with invitation {}", t.ticket)),
        _ => Ok(format!("th agent register --invitation {}", t.ticket)),
    }
}
