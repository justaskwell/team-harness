use super::super::{gemini, host};
use super::{
    Batch, Binding, Error, Pin, Record, Registry, Result, Selection, Send, Value, daemon, denied,
    directory, lock, parse, stale, state::Activation,
};

// Only the invitation lease spans host work. The registry lock guards
// preference changes and is never held while waiting for desktop input.
impl Batch {
    pub fn advance(&mut self, recheck: impl Fn() -> Result<()>) -> Result<Value> {
        if self.cancelled || self.expired() {
            return self.view(false);
        }
        for i in 0..self.targets.len() {
            if self.targets[i].activation == Activation::Launched && self.targets[i].peer.is_none()
            {
                continue;
            }
            if self.targets[i].pending.is_some()
                || matches!(
                    self.targets[i].blocker.as_deref(),
                    Some("CONTEXT_ISOLATION_UNVERIFIED" | "AGENT_BINDING_REQUIRED")
                )
            {
                continue;
            }
            if self.targets[i].record(self)?.is_some()
                || Record::compacted(&self.targets[i].question)?
            {
                continue;
            }
            self.targets[i].blocker = None;
            if let Err(e) = self.step(i, &recheck) {
                self.targets[i].blocker = Some(e.code);
            }
            self.save()?;
        }
        self.view(false)
    }

    fn step(&mut self, i: usize, recheck: &impl Fn() -> Result<()>) -> Result<()> {
        let t = &self.targets[i];
        let reg = Registry::load()?;
        self.source.live(&reg)?;
        if t.peer.is_none() {
            return self.activate(i, recheck);
        }
        let pin = t.peer.clone().ok_or_else(stale)?;
        pin.live(&reg)?;
        if !t.selected {
            // Matching profile names or a shared project are not live proofs.
            // Cross-application sends recheck again at the destination worker.
            if t.desktop == "chatgpt" {
                host::verify_desktop_destination(
                    &pin.binding.thread,
                    &pin.binding.cwd,
                    &pin.binding.account,
                )?;
            } else if pin.binding.project_mcp() {
                let live = super::super::claude::metadata::verify(&pin.binding)?;
                if live.interrupted {
                    return Err(Error::new(
                        4,
                        "AGENT_HOST_STOPPED",
                        "The desktop is stopped.",
                    ));
                }
            } else if !self.source.binding.project_mcp() || !pin.binding.uses_window() {
                pin.binding.verify()?;
            }
            recheck()?;
            let _registry = lock("registry")?;
            let reg = Registry::load()?;
            self.source.live(&reg)?;
            pin.live(&reg)?;
            if !self.options.temporary {
                let mut slot = self.source.slot(&t.desktop)?;
                if slot.pending.as_ref().is_some_and(|id| id != &self.id) {
                    return Err(Error::new(
                        4,
                        "INVITATION_PENDING",
                        "Resume or cancel the earlier invitation.",
                    ));
                }
                if slot.chosen != t.previous && slot.chosen.as_ref() != Some(&pin) {
                    return Err(stale());
                }
                if t.joined
                    && slot.pending.as_ref() != Some(&self.id)
                    && slot.chosen.as_ref() != Some(&pin)
                    || !t.joined
                        && self.options.peer.is_none()
                        && slot.chosen.as_ref() != Some(&pin)
                {
                    return Err(stale());
                }
                slot.chosen = Some(pin.clone());
                slot.pending = None;
                self.source.save_slot(&t.desktop, &slot)?;
            }
            self.targets[i].selected = true;
            self.save()?;
        }
        if let Some(text) = &self.task {
            let send = Send {
                invitation: Some(self.id.clone()),
                id: self.targets[i].question.clone(),
                kind: "ask".into(),
                text: text.clone(),
                target: pin.id.clone(),
                team: None,
                binding: self.source.binding.clone(),
            };
            let r = send.save_with(|_| {
                let reg = Registry::load()?;
                self.source.live(&reg)?;
                pin.live(&reg)?;
                if self.expired() {
                    return Err(stale());
                }
                recheck()
            })?;
            daemon::notify_agent(r.id());
        }
        Ok(())
    }

    fn activate(&mut self, i: usize, recheck: &impl Fn() -> Result<()>) -> Result<()> {
        if self.targets[i].activation != Activation::Unstarted {
            return Ok(());
        }
        let desktop = self.targets[i].desktop.clone();
        let reg = Registry::load()?;
        if desktop == "chatgpt" && self.targets[i].account.is_none() {
            self.targets[i].account = Some(host::desktop_account()?);
        }
        if desktop == "gemini" {
            let client = gemini::client_identity()?;
            if self.targets[i].client.is_some_and(|v| v != client) {
                return Err(stale());
            }
            self.targets[i].client = Some(client);
        }
        if desktop == "gemini" && self.targets[i].anchor.is_none() {
            // An anchor proves a project for opening a *new* root. It can
            // never be chosen as the recipient of this invitation.
            let mut anchors = reg.peers.iter().filter(|p| {
                p.binding.uses_window() && p.binding.project == self.source.binding.project
            });
            if let Some(one) = anchors.next()
                && anchors.next().is_none()
            {
                self.targets[i].anchor = Some(one.binding.clone());
            }
        }
        recheck()?;
        {
            let _registry = lock("registry")?;
            let reg = Registry::load()?;
            self.source.live(&reg)?;
            if !self.options.temporary {
                let mut slot = self.source.slot(&desktop)?;
                if let Some(id) = &slot.pending
                    && id != &self.id
                {
                    self.targets[i].pending = Some(id.clone());
                    return Err(Error::new(
                        4,
                        "INVITATION_PENDING",
                        "Reconcile the earlier activation first.",
                    ));
                }
                if slot.chosen != self.targets[i].previous
                    || self.options.mode != Selection::New && slot.chosen.is_some()
                {
                    return Err(stale());
                }
                slot.pending = Some(self.id.clone());
                self.source.save_slot(&desktop, &slot)?;
            }
            self.save()?;
            self.accept_ticket(i)?;
        }
        self.open_or_prompt(i, recheck)
    }

    fn open_or_prompt(&mut self, i: usize, recheck: &impl Fn() -> Result<()>) -> Result<()> {
        if let Some(anchor) = self.targets[i].anchor.clone() {
            if !daemon::listening() {
                return Err(Error::new(
                    4,
                    "DAEMON_NOT_READY",
                    "Check th daemon status before resuming this invitation.",
                ));
            }
            let ticket = self.targets[i].ticket.clone();
            let result = gemini::start_invite(&anchor, &ticket, &mut || {
                recheck()?;
                let _registry = lock("registry")?;
                let reg = Registry::load()?;
                self.source.live(&reg)?;
                reg.caller(&anchor)?;
                if self.targets[i].client != Some(gemini::client_identity()?) {
                    return Err(stale());
                }
                if !daemon::listening()
                    || self.expired()
                    || reg
                        .peers
                        .iter()
                        .filter(|p| p.binding.uses_window() && p.binding.project == anchor.project)
                        .count()
                        != 1
                {
                    return Err(stale());
                }
                self.targets[i].activation = Activation::Launched;
                self.save()
            });
            match result {
                Ok(thread) => self.targets[i].thread = Some(thread),
                Err(e)
                    if matches!(
                        e.data["step"].as_str(),
                        Some("managed_client" | "project_link")
                    ) =>
                {
                    self.targets[i].activation = Activation::Attended;
                }
                Err(e) => return Err(e),
            }
        } else {
            self.targets[i].activation = Activation::Attended;
        }
        Ok(())
    }
}

// Accept only from the actual target conversation. The invitation carries
// no right to register a different conversation or amend a team grant.
pub(in crate::agent) fn join(
    code: &str,
    b: &Binding,
    recheck: impl Fn() -> Result<()>,
) -> Result<Value> {
    let code = parse(code)?;
    let id = Batch::by_ticket(&code)?;
    let _lease = lock(&format!("invite-{id}"))?;
    let mut batch = Batch::load(&id)?.ok_or_else(denied)?;
    let i = batch
        .targets
        .iter()
        .position(|t| t.ticket == code)
        .ok_or_else(denied)?;
    verify_invitation(&batch, i, b)?;
    let t = &batch.targets[i];
    let name = t.name();
    let guard = lock("registry")?;
    let mut reg = Registry::load()?;
    batch.source.live(&reg)?;
    recheck()?;
    let is_automatic = t.activation == Activation::Launched;
    let profile = if let Some(pin) = &t.peer
        && reg.caller(b).is_ok()
    {
        pin.live(&reg)?.profile.clone()
    } else {
        if reg.retired.contains(&name)
            || reg
                .peers
                .iter()
                .any(|p| p.profile.name == name || p.binding.same_conversation(b))
        {
            return Err(denied());
        }
        if !batch.options.temporary && batch.source.slot(&t.desktop)?.pending.as_ref() != Some(&id)
        {
            return Err(stale());
        }
        let args = crate::cli::cli()
            .try_get_matches_from([
                "th",
                "agent",
                "register",
                &name,
                "--charter",
                "Project collaborator for a local invitation",
                "--doing",
                "Checking a local collaboration request",
            ])
            .map_err(|_| denied())?;
        directory::enroll(&mut reg, crate::cli::leaf(&args).1, b.clone(), &name)?;
        let peer = reg.peers.last_mut().ok_or_else(stale)?;
        // Record the exact native proof and allocated IDs first. After a
        // crash only this same verified conversation may finish enrollment.
        if let Some(pin) = &t.peer {
            peer.profile.peer_id.clone_from(&pin.id);
            peer.profile.revision.clone_from(&pin.revision);
        }
        let info = peer.profile.clone();
        batch.targets[i].peer = Some(Pin::of(peer));
        batch.targets[i].joined = true;
        batch.targets[i].blocker = None;
        batch.save()?;
        reg.save()?;
        info
    };
    drop(guard);
    // Only the adapter that proves the launch, first input and identity can
    // complete the handoff automatically. Manual handoffs remain reviewable.
    if is_automatic && !batch.targets[i].selected {
        if let Err(e) = batch.step(i, &recheck) {
            batch.targets[i].blocker = Some(e.code);
        }
        batch.save()?;
    }
    let ready = daemon::notify_agent("registry");
    directory::registration_receipt(&reg.device, &profile, true, None, ready)
}

fn verify_invitation(batch: &Batch, i: usize, b: &Binding) -> Result<()> {
    let t = &batch.targets[i];
    if batch.cancelled
        || batch.expired()
        || batch.options.mode == Selection::Blind
        || batch.options.mode == Selection::Existing
        || batch.source.binding.project != b.project
        || b.same_conversation(&batch.source.binding)
        || directory::desktop(b) != t.desktop
        || t.thread.as_ref().is_some_and(|id| id != &b.thread)
        || t.account.as_ref().is_some_and(|a| a != &b.account)
        || t.peer
            .as_ref()
            .is_some_and(|p| !t.joined || &p.binding != b)
    {
        return Err(denied());
    }
    if t.desktop == "claude" && !t.joined {
        let live = super::super::claude::metadata::verify(b)?;
        let created = live
            .transcript
            .symlink_metadata()?
            .created()
            .ok()
            .and_then(|ts| ts.duration_since(std::time::UNIX_EPOCH).ok());
        if live.interrupted || created.is_none_or(|age| age.as_secs() < batch.issued) {
            return Err(denied());
        }
    }
    if t.desktop == "chatgpt" {
        if t.account.as_ref() != Some(&b.account) {
            return Err(denied());
        }
        host::verify_desktop(&b.thread, &b.cwd, &b.account, batch.issued)?;
    }
    if t.activation == Activation::Unstarted {
        return Err(denied());
    }
    if t.anchor
        .as_ref()
        .is_some_and(|anchor| !gemini::same_project(anchor, b))
    {
        return Err(denied());
    }
    if t.desktop == "gemini" {
        if t.client != Some(gemini::client_identity()?) {
            return Err(denied());
        }
        if !t.joined {
            if t.activation == Activation::Launched && t.anchor.is_some() {
                gemini::verify_invite(b, &t.ticket)?;
            } else if t.activation == Activation::Attended {
                gemini::verify_attended(b, &t.ticket)?;
            } else {
                return Err(denied());
            }
        }
    }
    Ok(())
}
