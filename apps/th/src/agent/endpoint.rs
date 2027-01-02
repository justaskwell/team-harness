//! An admitted destination carries exactly one host proof. An observation
//! or a process ancestry hint cannot be turned into a binding.
use super::{
    claude, gemini,
    host::{self, Delivery, Journal},
    store::{Attempt, Binding, denied, lock, parse},
};
use super::{
    directory::project,
    store::{Peer, stale},
};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::env;
use std::fs::File;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Host {
    Codex,
    Gemini(gemini::Desktop),
    Claude(claude::metadata::Desktop),
}

// The native proof determines the adapter. Registrations never supply capability flags.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(super) enum Adapter {
    NativeQueue,
    ProjectWindow,
    ProjectInbox,
}

impl Adapter {
    pub fn name(self) -> &'static str {
        match self {
            Self::NativeQueue => "codex",
            Self::ProjectWindow => "gemini",
            Self::ProjectInbox => "claude",
        }
    }

    // Team delivery requires both live admission and native input verification.
    // Existence of a diagnostic, relay, MCP tool or CLI is insufficient.
    pub fn team(self) -> bool {
        matches!(
            self,
            Self::NativeQueue | Self::ProjectWindow | Self::ProjectInbox
        )
    }
}

pub(super) fn caller() -> Result<Binding> {
    caller_with_reader().map(|(binding, _)| binding)
}

// A direct input is pinned for this invocation, not evidence of approval.
// Claude Code verifies its root tool and native turn through MCP instead.
#[derive(PartialEq, Eq)]
pub(super) enum AutopilotOrigin {
    Direct(super::autopilot::Direct),
    Codex {
        request: String,
        attempt: String,
        turn: String,
        body: String,
    },
    Gemini {
        request: String,
        digest: String,
    },
}

impl AutopilotOrigin {
    pub fn read() -> Result<(Binding, Self)> {
        let (b, mut reader) = caller_with_reader()?;
        let origin = match &mut reader {
            Reader::Chat(r) => r.autopilot_input(&b.thread)?,
            Reader::Gemini(_) => gemini::autopilot_input(&b)?,
            Reader::Claude(_) => return Err(denied()),
        };
        Ok((b, origin))
    }

    // Only run host IO outside the registry and request locks.
    pub fn refresh(&self, b: &Binding) -> Result<()> {
        let (current, input) = Self::read()?;
        if &current != b || &input != self {
            return Err(denied());
        }
        Ok(())
    }

    pub fn direct(&self) -> Option<&super::autopilot::Direct> {
        match self {
            Self::Direct(input) => Some(input),
            _ => None,
        }
    }

    pub fn request(&self) -> Option<&str> {
        match self {
            Self::Direct(_) => None,
            Self::Gemini { request, .. } | Self::Codex { request, .. } => Some(request),
        }
    }

    // Re-read the saved direction, attempt, binding and grant under the
    // registry lock. A heartbeat alone must not invalidate a live input.
    pub fn check(&self, b: &Binding) -> Result<()> {
        let Some(id) = self.request() else {
            return Ok(());
        };
        let saved = super::store::Record::get(id).map_err(|_| denied())?;
        let reply = saved.answer.is_some();
        let attempt = saved.attempt(reply).ok_or_else(denied)?;
        if saved.route.is_some()
            || saved.autopilot.is_none()
            || saved.exchange.kind != "ask"
            || saved.endpoint(reply) != Some(b)
            || saved.shutdown().is_some()
            || !attempt.submitted
            || !matches!(attempt.stage.as_str(), "queued" | "running")
            || !b.accepts_turn(attempt)
            || attempt.stalled()
            || attempt.error.is_some() && !(b.uses_window() && attempt.observation_deferred())
            || !self.matches(attempt, &saved.body(reply))
            || !super::store::Registry::load()?.authorized(&saved)
        {
            return Err(denied());
        }
        Ok(())
    }

    fn matches(&self, a: &Attempt, notice: &str) -> bool {
        match self {
            Self::Codex {
                body,
                attempt,
                turn,
                ..
            } => {
                body == notice
                    && attempt == &a.id
                    && a.turn_id.as_ref().map_or_else(
                        || a.stage == "queued" && a.native_id.is_some(),
                        |actual| actual == turn,
                    )
            }
            Self::Gemini { digest, .. } => {
                use sha2::{Digest, Sha256};
                &format!("{:x}", Sha256::digest(notice.as_bytes())) == digest
            }
            Self::Direct(_) => false,
        }
    }
}

pub(super) enum Reader {
    Chat(Box<host::Reader>),
    Gemini(Binding),
    Claude(Binding),
}
// The proof is valid for one read of this exact attempt. Only the
// native queue can supply an independently observed first turn ID.
pub(super) enum InputProof {
    Missing,
    Matched,
    NativeTurn(String),
}
impl InputProof {
    fn native(turn: Option<String>) -> Self {
        turn.map_or(Self::Missing, Self::NativeTurn)
    }
    pub fn matched(&self) -> bool {
        !matches!(self, Self::Missing)
    }
    pub fn turn(&self) -> Option<&str> {
        match self {
            Self::NativeTurn(id) => Some(id),
            _ => None,
        }
    }
}
impl Reader {
    pub fn verify_input(
        &mut self,
        attempt: &str,
        body: &str,
        turn: Option<&str>,
    ) -> Result<InputProof> {
        let matched = match self {
            Self::Chat(r) => return r.current(attempt, body, turn).map(InputProof::native),
            Self::Gemini(b) => super::gemini::current(b, body)?,
            Self::Claude(b) => super::claude::inbox::current(b, body, turn)?,
        };
        Ok(if matched {
            InputProof::Matched
        } else {
            InputProof::Missing
        })
    }
    pub fn reply_proof(
        &mut self,
        d: &host::Delivery<'_>,
        turn: Option<&str>,
    ) -> Result<InputProof> {
        match self {
            Self::Chat(r) => r.can_reply(d, turn).map(InputProof::native),
            _ => self.verify_input(d.attempt, d.body, turn),
        }
    }
}
pub(super) fn caller_with_reader() -> Result<(Binding, Reader)> {
    use super::ancestry::{Source, source};
    let thread = match source()? {
        Source::Gemini => {
            let binding = super::gemini::caller()?;
            return Ok((binding.clone(), Reader::Gemini(binding)));
        }
        Source::Codex(id) => parse(id.to_str().ok_or_else(denied)?).map_err(|_| denied())?,
        _ => return Err(denied()),
    };
    let current = env::current_dir()?.canonicalize()?;
    let (found, reader) = host::Reader::open(&thread)?;
    let root = project(&found.cwd).unwrap_or_else(|| found.cwd.clone());
    if !current.starts_with(&root) || project(&current) != project(&found.cwd) {
        return Err(denied());
    }
    Ok((
        Binding {
            host: Host::Codex,
            thread,
            cwd: found.cwd,
            project: root,
            account: found.account,
        },
        Reader::Chat(Box::new(reader)),
    ))
}
pub(super) fn rebind(peer: &Peer, next: &Binding, replace: Option<&str>) -> Result<()> {
    let previous = &peer.binding;
    let profile = &peer.profile;
    let required = || {
        Error::new(
            4,
            "AGENT_REPLACEMENT_REQUIRED",
            "Review the current project and revision before using --replace REV with a charter.",
        )
    };
    match (&previous.host, &next.host) {
        // Reopening a Desktop Code root changes its processes and socket.
        // This exception only replaces a registration, never an exchange.
        (Host::Claude(old), Host::Claude(new)) => {
            if old.host_session != new.host_session
                || previous.thread != next.thread
                || previous.account != next.account
                || previous.project != next.project
                || previous.cwd != next.cwd
            {
                return Err(denied());
            }
            if replace.is_none() {
                return Err(required().data(json!({
                    "name":profile.name, "peer_id":profile.peer_id,
                    "project":profile.project, "revision":profile.revision
                })));
            }
            if replace != Some(profile.revision.as_str()) {
                return Err(stale());
            }
        }
        (Host::Claude(_), _) | (_, Host::Claude(_)) => return Err(denied()),
        _ => {
            if replace != Some(profile.revision.as_str()) {
                return Err(required().data(json!({
                    "name":profile.name, "peer_id":profile.peer_id,
                    "project":previous.project, "revision":profile.revision
                })));
            }
            if !previous.same_host(next)
                || previous.project != next.project
                || previous.account != next.account
            {
                return Err(denied());
            }
        }
    }
    Ok(())
}

impl Binding {
    pub fn adapter(&self) -> Adapter {
        match self.host {
            Host::Codex => Adapter::NativeQueue,
            Host::Gemini(_) => Adapter::ProjectWindow,
            Host::Claude(_) => Adapter::ProjectInbox,
        }
    }

    pub fn project_mcp(&self) -> bool {
        self.adapter() == Adapter::ProjectInbox
    }

    pub fn detects_stop_before_submit(&self) -> bool {
        self.adapter() == Adapter::ProjectInbox
    }

    pub fn same_host(&self, other: &Self) -> bool {
        std::mem::discriminant(&self.host) == std::mem::discriminant(&other.host)
    }

    // Threads in different native namespaces can have the same UUID.
    pub fn same_conversation(&self, other: &Self) -> bool {
        self.same_host(other) && self.thread == other.thread
    }

    pub fn lock_destination(&self) -> Result<File> {
        let host = self.adapter().name();
        lock(&format!("destination-{host}-{}", parse(&self.thread)?))
    }

    pub fn worker_key(&self) -> &str {
        match self.host {
            Host::Codex => &self.thread,
            Host::Gemini(_) => "gemini-window",
            Host::Claude(ref c) => &c.host_session,
        }
    }

    pub fn uses_window(&self) -> bool {
        self.adapter() == Adapter::ProjectWindow
    }

    pub fn requires_live_turn(&self) -> bool {
        self.adapter() != Adapter::NativeQueue
    }

    pub(super) fn valid_address(&self) -> bool {
        th_mailbox::valid_id(&self.thread)
            && !self.account.is_empty()
            && self.project.is_absolute()
            && self.cwd.starts_with(&self.project)
            && match &self.host {
                Host::Codex => true,
                Host::Gemini(b) => b.valid_address(),
                Host::Claude(c) => {
                    c.code > 1
                        && c.app > 1
                        && c.mcp > 1
                        && !c.host_session.is_empty()
                        && !c.proc_start.is_empty()
                        && c.socket_ino != 0
                }
            }
    }

    pub fn accepts_team(&self) -> bool {
        self.valid_address() && self.adapter().team()
    }

    pub fn accepts_turn(&self, attempt: &Attempt) -> bool {
        // A deferred observation cannot authorize a reply. Leave only
        // a previously observed live window eligible for a fresh proof.
        !self.requires_live_turn()
            || attempt.stage == "running"
                && (attempt.error.is_none() || self.uses_window() && attempt.observation_deferred())
    }

    // Only a same-application local caller may reject a known stale target early.
    // Device-local proof is never required on a remote sender. Every worker
    // rechecks its destination before acting, including after a successful save.
    pub fn preflight(&self, sender: &Self, team: bool) -> Result<()> {
        if !self.valid_address() || !sender.valid_address() {
            return Err(denied());
        }
        if team {
            return if self.accepts_team() && sender.accepts_team() {
                Ok(())
            } else {
                Err(denied())
            };
        }
        if !self.same_host(sender) {
            return Ok(());
        }
        self.verify()
    }

    pub(super) fn verify(&self) -> Result<()> {
        match self.host {
            Host::Codex => {
                let actual = host::verify(&self.thread)?;
                if actual.account != self.account || actual.cwd != self.cwd {
                    return Err(denied());
                }
                Ok(())
            }
            Host::Claude(_) => claude::metadata::verify(self).map(|_| ()),
            // A busy window permits saving. Submission still requires the
            // worker's fresh account check and a single-use permit.
            Host::Gemini(_) => match gemini::verify(self) {
                Err(e) if matches!(e.code.as_str(), "AGENT_HOST_PAUSED" | "BUSY") => Ok(()),
                result => result,
            },
        }
    }

    pub fn deliver(
        &self,
        body: &str,
        attempt: &Attempt,
        job: &impl Journal,
        history_only: bool,
    ) -> Result<()> {
        let delivery = Delivery {
            thread: &self.thread,
            cwd: &self.cwd,
            account: &self.account,
            attempt: &attempt.id,
            body,
            submitted: attempt.submitted,
        };
        match self.host {
            Host::Codex if history_only => host::check_receipt(&delivery, job),
            Host::Codex => host::deliver(delivery, job),
            Host::Claude(_) => claude::inbox::deliver(
                self,
                &delivery,
                job,
                history_only,
                attempt.turn_id.as_deref(),
            ),
            Host::Gemini(_) => gemini::deliver(self, &delivery, job, history_only),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn current_window_proof_survives_only_non_authoritative_observer_changes() {
        let window: Binding = serde_json::from_value(address(&gemini(10))).unwrap();
        let codex: Binding = serde_json::from_value(address(&json!("codex"))).unwrap();
        let mut original = Attempt::new();
        original.submitted = true;
        original.stage = "running".into();
        let mut held = original.clone();
        held.owner = Some(101);
        held.process_group = Some(101);
        let same = |b, a, mut next: Attempt| {
            super::super::normalize_observer(b, a, &mut next);
            &next == a
        };
        assert!(same(&window, &original, held.clone()));
        assert!(!same(&codex, &original, held.clone()));
        for error in ["AGENT_OBSERVATION_BUSY", "AGENT_HOST_TIMEOUT"] {
            let mut released = original.clone();
            released.updated += 1;
            released.error = Some(error.into());
            assert!(same(&window, &held, released));
        }
        for error in [
            "AGENT_ACCESS_REQUIRED",
            "AGENT_HOST_STOPPED",
            "AGENT_SHUTDOWN_UNCERTAIN",
            "AGENT_HOST_PAUSED",
            "AGENT_HOST_APPROVAL",
            "AGENT_HOST_UNSUPPORTED",
        ] {
            let mut blocked = held.clone();
            blocked.error = Some(error.into());
            assert!(!same(&window, &original, blocked));
        }
        let mut different = held.clone();
        different.id = crate::agent::store::uuid();
        assert!(!same(&window, &original, different));
        for stage in ["completed", "pending_approval", "stopped", "submitting"] {
            let mut changed = held.clone();
            changed.stage = stage.into();
            assert!(!same(&window, &original, changed));
        }
    }

    fn address(host: &Value) -> Value {
        json!({"thread":"13c7411d-10fd-4541-9941-5b24eaf5bd2a", "cwd":"/work", "project":"/work",
            "account":"synthetic", "host":host})
    }
    fn gemini(id: u32) -> Value {
        json!({"gemini":{"project":"13c7411d-10fd-4541-9941-5b24eaf5bd2b",
            "pid":id, "helper":99, "trajectory":vec![1u8;32]}})
    }
    #[test]
    fn a_binding_requires_one_explicit_supported_host() {
        let mut untyped = address(&Value::Null);
        untyped.as_object_mut().unwrap().remove("host");
        assert!(serde_json::from_value::<Binding>(untyped.clone()).is_err());
        untyped["gemini"] = gemini(10)["gemini"].clone();
        assert!(serde_json::from_value::<Binding>(untyped).is_err());
        for host in [
            Value::Null,
            json!("claude"),
            json!({"gemini":null}),
            json!({"codex":null,"gemini":{}}),
        ] {
            assert!(serde_json::from_value::<Binding>(address(&host)).is_err());
        }
        for host in [json!("codex"), gemini(10)] {
            let original = address(&host);
            let verified: Binding = serde_json::from_value(original.clone()).unwrap();
            assert_eq!(serde_json::to_value(verified).unwrap(), original);
        }
    }

    #[test]
    fn routing_needs_no_foreign_installation_or_team_target_process() {
        let hosts = [
            gemini(10),
            json!("codex"),
            json!({"claude":{
                "code":11, "mcp":12, "desktop":13, "host_session":"synthetic",
                "proc_start":"synthetic", "processes":vec![0;32], "socket_dev":1, "socket_ino":2
            }}),
        ]
        .map(|h| serde_json::from_value::<Binding>(address(&h)).unwrap());
        for sender in &hosts {
            for target in &hosts {
                target.preflight(sender, true).unwrap();
                if !target.same_host(sender) {
                    target.preflight(sender, false).unwrap();
                    assert!(!target.same_conversation(sender));
                }
            }
        }
    }

    #[test]
    fn a_thread_id_is_scoped_to_its_host_and_does_not_prove_the_destination() {
        let codex: Binding = serde_json::from_value(address(&json!("codex"))).unwrap();
        let desktop: Binding = serde_json::from_value(address(&gemini(10))).unwrap();
        let relaunched: Binding = serde_json::from_value(address(&gemini(20))).unwrap();
        assert!(!desktop.same_host(&codex));
        assert!(!desktop.same_conversation(&codex));
        assert_ne!(desktop.worker_key(), codex.worker_key());
        assert!(desktop.same_conversation(&relaunched));
        assert_ne!(desktop, relaunched);
        assert!(codex.accepts_team());
        assert!(desktop.accepts_team());
        let mut a = Attempt::new();
        assert!(!desktop.accepts_turn(&a));
        a.stage = "running".into();
        a.submitted = true;
        assert!(desktop.accepts_turn(&a));
        a.error = Some("AGENT_HOST_TIMEOUT".into());
        assert!(desktop.accepts_turn(&a));
        a.submitted = false;
        assert!(!desktop.accepts_turn(&a));
        a.submitted = true;
        a.error = Some("AGENT_HOST_UNSUPPORTED".into());
        assert!(!desktop.accepts_turn(&a));
        a.error = Some("AGENT_HOST_STOPPED".into());
        assert!(!desktop.accepts_turn(&a));
    }
}
