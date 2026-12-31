//! The daemon issues a durable attempt before spawning a worker. Only that
//! attempt may submit. Queue and turn observations survive cancellation.
use super::{
    host::Journal,
    mailbox, polling,
    store::{Attempt, Binding, Record, Registry, denied, group_live, lock, now, parse, stale},
};
use crate::{Error, Result, daemon};
use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

// Internal control flow only. Never clear an actual authorization failure.
const DEFER_RECEIPT: &str = "AGENT_RECEIPT_DEFERRED";

struct Job {
    id: String,
    attempt: String,
    target: Binding,
    reply: bool,
    // A completed return can restore the old work direction. A worker
    // with a pre-answer queue snapshot still must not resume that queue.
    answered: bool,
    // Fixed before the worker starts. A live worker cannot turn a permission
    // failure into a queue mutation by falling back to this mode.
    receipt_only: bool,
}
impl Job {
    fn can_defer(&self, a: &Attempt) -> bool {
        !self.reply
            && a.id == self.attempt
            && a.observable_question(&self.target)
            && !a.stalled()
            && !a.uncertain_shutdown()
    }

    fn check_direction(&self, r: &Record) -> Result<()> {
        let reg = Registry::load()?;
        let allowed = if self.receipt_only {
            super::autopilot::inspect_closed(&reg, r, self.reply)
        } else {
            reg.authorized(r)
        };
        if !allowed || r.endpoint(self.reply) != Some(&self.target) {
            return Err(denied());
        }
        if r.work_direction() == Some(self.reply) && r.answer.is_some() == self.answered {
            return Ok(());
        }
        // A reply can win while the worker is starting or checking the
        // original queue. Yield before any host action. Once the reply has
        // priority, the question can only be reconciled from history.
        if r.answer.is_some() && r.question.as_ref().is_some_and(|a| self.can_defer(a)) {
            return Err(Error::new(
                4,
                DEFER_RECEIPT,
                "The reply took priority over receipt inspection.",
            ));
        }
        Err(denied())
    }

    fn with_claim<T>(
        &self,
        require_live: bool,
        apply: impl FnOnce(&mut Attempt) -> Result<T>,
    ) -> Result<T> {
        let _directory = lock("registry")?;
        let _request = lock(&self.id)?;
        let mut r = Record::get(&self.id)?;
        if require_live {
            self.check_direction(&r)?;
        }
        let attempt = r
            .slot(self.reply)
            .as_mut()
            .filter(|a| a.id == self.attempt)
            .ok_or_else(stale)?;
        let outcome = apply(attempt)?;
        // A failed spawn or a worker lost before admission releases the
        // same claim as a normal preflight error. Keep possible writes
        // at their recorded submission stage for reconciliation.
        if attempt.owner.is_none() && attempt.error.is_some() && attempt.stage == "claimed" {
            attempt.stage = "blocked".into();
        }
        attempt.updated = now();
        r.save()?;
        Ok(outcome)
    }
    fn live(&self) -> Result<Record> {
        let r = Record::get(&self.id)?;
        let a = r.attempt(self.reply).ok_or_else(stale)?;
        if a.id != self.attempt || a.owner != Some(std::process::id()) || a.stopped() {
            return Err(denied());
        }
        self.check_direction(&r)?;
        Ok(r)
    }
}
impl Journal for Job {
    fn lock(&self) -> Result<File> {
        self.target.lock_destination()
    }
    fn check(&self) -> Result<()> {
        daemon::worker_parent()?;
        self.live()?;
        Ok(())
    }
    fn heartbeat(&self) -> Result<()> {
        self.with_claim(false, |a| {
            if a.owner != Some(std::process::id()) {
                return Err(stale());
            }
            Ok(())
        })
    }
    fn eligible(&self, attempt: &str, body: &str) -> bool {
        let Ok(reg) = Registry::load() else {
            return false;
        };
        // The body carries a local receipt ID. It is only a lookup hint:
        // verify the full input and attempt against fresh durable state.
        let Some(id) = body.split_whitespace().nth(3) else {
            return false;
        };
        Record::get(id).is_ok_and(|r| {
            let Some(reply) = r.direction() else {
                return false;
            };
            r.endpoint(reply) == Some(&self.target)
                && r.attempt(reply)
                    .is_some_and(|a| a.id == attempt && a.submitted && !a.stopped() && !a.stalled())
                && reg.authorized(&r)
                && r.body(reply) == body
        })
    }
    fn record(&self, stage: &str, native: Option<&str>, turn: Option<&str>) -> Result<()> {
        self.progress(stage, native, turn, None)
    }
    fn snapshot(&self, turn: &str, digest: [u8; 32]) -> Result<()> {
        self.progress("running", None, Some(turn), Some(digest))
    }
}
impl Job {
    fn progress(
        &self,
        stage: &str,
        native: Option<&str>,
        turn: Option<&str>,
        snapshot: Option<[u8; 32]>,
    ) -> Result<()> {
        if self.receipt_only && !matches!(stage, "running" | "completed" | "stopped") {
            return Err(denied());
        }
        self.with_claim(stage == "submitting", |a| {
            if a.owner != Some(std::process::id()) {
                return Err(stale());
            }
            if native.zip(a.native_id.as_deref()).is_some_and(|(new,old)|new!=old)
                || turn.zip(a.turn_id.as_deref()).is_some_and(|(new,old)|new!=old) {
                return Err(Error::new(5, "AGENT_OUTCOME_UNCERTAIN", "The host reported a different item for this attempt. Inspect the original conversation."));
            }
            match snapshot {
                Some(digest) if a.observation.is_some_and(|(old, _)| old == digest) => {
                    if a.stalled() {
                        return Err(Error::new(5, "AGENT_OUTCOME_UNCERTAIN",
                            "The original turn stopped showing progress. Inspect the host before recovery."));
                    }
                }
                next => a.observation = next.map(|digest| (digest, now())),
            }
            a.stage = stage.into();
            a.submitted = true;
            if let Some(n) = native {
                a.native_id = Some(n.into());
            }
            if let Some(t) = turn {
                a.turn_id = Some(t.into());
            }
            Ok(())
        })
    }
}
// An interrupted host must never slide back into ordinary recovery. No
// delivery occurred in this case, so there is no native turn to invent.
fn record_pre_submit_stop(attempt: &mut Attempt) {
    if !attempt.submitted && attempt.error.as_deref() == Some("AGENT_HOST_STOPPED") {
        attempt.stage = "stopped".into();
        attempt.retry = false;
    }
}
#[test]
fn stopped_before_submission_needs_explicit_recovery() {
    let mut a = Attempt::new();
    a.error = Some("AGENT_HOST_STOPPED".into());
    a.retry = true;
    record_pre_submit_stop(&mut a);
    assert!(a.stopped() && !a.retry && !a.submitted && a.turn_id.is_none());
    assert!(!Workers::desktop_due(&a, 0, u64::MAX));
    let mut other = Attempt::new();
    other.error = Some("AGENT_HOST_PAUSED".into());
    record_pre_submit_stop(&mut other);
    assert!(!other.stopped());
}

fn run_job(job: &Job) -> Result<()> {
    let mut r = job.live()?;
    let history_only = |r: &Record| {
        job.receipt_only
            || !job.reply && r.answer.is_some()
            || r.attempt(job.reply).is_some_and(Attempt::timed_out)
    };
    if !history_only(&r)
        && let Some(route) = &r.route
    {
        let refreshed = mailbox::check(&route.resolve()?, &r.exchange, &route.device)?;
        polling::import(route, refreshed)?;
        r = job.live()?;
    }
    let target = r.endpoint(job.reply).ok_or_else(stale)?;
    if r.route.is_some() && !target.accepts_team() {
        return Err(denied());
    }
    target.deliver(
        &r.body(job.reply),
        r.attempt(job.reply).ok_or_else(stale)?,
        job,
        history_only(&r),
    )
}
pub fn worker(id: &str, attempt: &str) -> Result<()> {
    let id = parse(id)?;
    let attempt = parse(attempt)?;
    let parent = daemon::worker_parent()?.as_raw_pid();
    if nix::unistd::getpgrp() != Pid::this() {
        return Err(denied());
    }
    let _lease = lock(&format!("attempt-{attempt}"))?;
    let r = Record::get(&id)?;
    // Claim exactly the attempt the daemon issued, even if an answer
    // arrived between spawn and the worker taking the lease.
    let reply = match (
        r.question.as_ref().is_some_and(|a| a.id == attempt),
        r.response.as_ref().is_some_and(|a| a.id == attempt),
    ) {
        (true, false) => false,
        (false, true) => true,
        _ => return Err(stale()),
    };
    let target = r.endpoint(reply).ok_or_else(stale)?.clone();
    let job = Job {
        id,
        attempt,
        target,
        reply,
        answered: r.answer.is_some(),
        receipt_only: r.autopilot.is_some()
            && super::autopilot::inspect_closed(&Registry::load()?, &r, reply),
    };
    let parent = u32::try_from(parent).map_err(|_| denied())?;
    let claim = job.with_claim(true, |a| {
        if a.owner != Some(parent) {
            return Err(stale());
        }
        a.owner = Some(std::process::id());
        a.process_group = a.owner;
        Ok(())
    });
    let (owner, result) = match claim {
        Ok(()) => (std::process::id(), run_job(&job)),
        Err(e) if e.code == DEFER_RECEIPT => (parent, Err(e)),
        Err(e) => return Err(e),
    };
    if result
        .as_ref()
        .is_err_and(|e| e.code == DEFER_RECEIPT && e.data["shutdown_uncertain"] != true)
    {
        return job.with_claim(false, |a| {
            if a.owner != Some(owner) || !job.can_defer(a) {
                return Err(stale());
            }
            a.owner = None;
            a.process_group = None;
            // The immutable answer forces history_only in run_job.
            a.retry = true;
            Ok(())
        });
    }
    job.with_claim(false, |a| {
        if a.owner == Some(std::process::id()) {
            a.owner = None;
            a.error = result.as_ref().err().map(|e| {
                if e.data["shutdown_uncertain"] == true {
                    "AGENT_SHUTDOWN_UNCERTAIN".into()
                } else {
                    e.code.clone()
                }
            });
            if job.target.detects_stop_before_submit() {
                record_pre_submit_stop(a);
            }
            if !a.uncertain_shutdown() {
                a.process_group = None;
            }
        }
        Ok(())
    })?;
    result
}

struct Running {
    job: Job,
    child: Child,
    activity: Instant,
    stopping: Option<Instant>,
}
impl Running {
    fn exited(&mut self) -> bool {
        use rustix::process::{WaitId, WaitIdOptions as Flags, waitid};
        let pid = rustix::process::Pid::from_raw(self.child.id().cast_signed()).expect("child PID");
        // Keep the leader waitable while cleaning up same-group descendants
        // of the temporary server. An old persisted PGID is never signalled.
        match waitid(
            WaitId::Pid(pid),
            Flags::EXITED | Flags::NOHANG | Flags::NOWAIT,
        ) {
            Ok(Some(_)) => {
                let _ = killpg(Pid::from_raw(pid.as_raw_pid()), Signal::SIGKILL);
                matches!(self.child.try_wait(), Ok(Some(_)))
            }
            Err(rustix::io::Errno::CHILD) => true,
            Err(_) => matches!(self.child.try_wait(), Ok(Some(_))),
            Ok(None) => false,
        }
    }
}
#[derive(Default)]
pub(super) struct Workers {
    running: BTreeMap<String, Running>,
    // Reconcile interrupted submissions once at startup. Follow new
    // evidence or a live host handoff without submitting a second item.
    checked: BTreeSet<String>,
    // One fresh worker per daemon lifetime for a read-only preflight timeout.
    retried: BTreeSet<String>,
}
impl Workers {
    pub fn count(&self) -> usize {
        self.running.len()
    }
    pub fn reap(&mut self, stop: bool) -> usize {
        self.running.retain(|_, w| {
            if w.exited() {
                // A killed worker may have handed off before it could persist a receipt.
                let _ = w.job.with_claim(false, |a| {
                    if !a
                        .owner
                        .is_some_and(|p| p == w.child.id() || p == std::process::id())
                    {
                        return Err(stale());
                    }
                    a.owner = None;
                    a.error = Some(
                        if group_live(w.child.id()) {
                            a.process_group = Some(w.child.id());
                            "AGENT_SHUTDOWN_UNCERTAIN"
                        } else if a.submitted {
                            a.process_group = None;
                            "AGENT_OUTCOME_UNCERTAIN"
                        } else {
                            a.process_group = None;
                            "AGENT_WORKER_FAILED"
                        }
                        .into(),
                    );
                    Ok(())
                });
                return false;
            }
            // Only signal a group while we still own its unreaped leader. Native
            // RPCs update the lease for a verified running turn, never on silence.
            let group = Pid::from_raw(w.child.id().cast_signed());
            if let Some(sent) = w.stopping {
                if sent.elapsed() >= Duration::from_secs(if stop { 3 } else { 5 }) {
                    let _ = killpg(group, Signal::SIGKILL);
                }
            } else if stop || w.activity.elapsed() >= Duration::from_secs(125) {
                let progress = !stop
                    && Record::get(&w.job.id).is_ok_and(|r| {
                        r.attempt(w.job.reply).is_some_and(|a| {
                            a.id == w.job.attempt
                                && a.owner == Some(w.child.id())
                                && a.stage == "running"
                                && now().saturating_sub(a.updated) < 45
                        })
                    });
                if progress {
                    w.activity = Instant::now();
                } else {
                    let _ = kill(group, Signal::SIGTERM);
                    w.stopping = Some(Instant::now());
                }
            }
            true
        });
        self.running.len()
    }
    fn retry_preflight(&self, a: &Attempt) -> bool {
        !a.submitted
            && a.native_id.is_none()
            && a.turn_id.is_none()
            && a.stage == "blocked"
            && a.error.as_deref() == Some("AGENT_HOST_TIMEOUT")
            && now().saturating_sub(a.updated) >= 2
            && !self.retried.contains(&a.id)
    }
    fn reconcile(&self, a: &Attempt) -> bool {
        let startup = !self.checked.contains(&a.id)
            && (a.submitted
                || matches!(
                    a.error.as_deref(),
                    Some("AGENT_WORKER_FAILED" | "AGENT_HOST_PAUSED")
                ));
        let observing = (a.error.is_none() || a.timed_out())
            && matches!(a.stage.as_str(), "queued" | "running")
            && now().saturating_sub(a.updated) >= 30;
        startup || observing
    }
    // Temporary UI contention never discards the original request. Age the
    // checks while a user is working. A submitted attempt remains inspect-only.
    fn desktop_due(a: &Attempt, issued: u64, time: u64) -> bool {
        if a.stopped()
            || !a.observation_deferred()
                && !matches!(a.error.as_deref(), Some("AGENT_HOST_PAUSED" | "BUSY"))
        {
            return false;
        }
        let interval = match a.updated.saturating_sub(issued) {
            0..=30 => 5,
            31..=120 => 15,
            121..=600 => 30,
            _ => 60,
        };
        time.saturating_sub(a.updated) >= interval
    }

    fn destination_busy(rows: &[Record], target: &Binding) -> bool {
        rows.iter().any(|other| {
            [false, true].iter().any(|&side| {
                other
                    .endpoint(side)
                    .is_some_and(|p| p.same_conversation(target))
                    && other
                        .attempt(side)
                        .is_some_and(|a| a.uncertain_shutdown() || a.in_use())
            })
        })
    }

    pub fn admit(&mut self, r: &Record, rows: &[Record], network: &polling::Poller) -> Result<()> {
        if self.running.len() >= 4 {
            return Ok(());
        }
        let Some(reply) = r.work_direction() else {
            return Ok(());
        };
        let target = r.endpoint(reply).ok_or_else(stale)?;
        let worker_key = target.worker_key();
        if self.running.contains_key(worker_key) {
            return Ok(());
        }
        let mut retry_preflight = false;
        if let Some(a) = r.attempt(reply) {
            if a.stopped() || a.in_use() {
                return Ok(());
            }
            if a.owner.is_none() && !a.retry {
                retry_preflight = self.retry_preflight(a);
                let eligible = retry_preflight
                    || self.reconcile(a)
                    || network.reconnected(r, a)
                    || target.requires_live_turn() && Self::desktop_due(a, r.issued, now());
                if !eligible {
                    return Ok(());
                }
            }
        }
        if Self::destination_busy(rows, target) {
            return Ok(());
        }
        let owner = std::process::id();
        let id = {
            let _reg = lock("registry")?;
            let _req = lock(r.id())?;
            let mut fresh = Record::get(r.id())?;
            let reg = Registry::load()?;
            if &fresh != r
                || !(reg.authorized(&fresh)
                    || super::autopilot::inspect_closed(&reg, &fresh, reply))
            {
                return Ok(());
            }
            let a = fresh.slot(reply).get_or_insert_with(Attempt::new);
            a.owner = Some(owner);
            a.updated = now();
            // Preserve the timeout until the worker chooses read-only recovery.
            if a.retry || !a.timed_out() {
                a.error = None;
            }
            a.retry = false;
            let id = a.id.clone();
            fresh.save()?;
            id
        };
        if retry_preflight {
            self.retried.insert(id.clone());
        }
        self.checked.insert(id.clone());
        let job = Job {
            id: r.id().into(),
            attempt: id.clone(),
            target: target.clone(),
            reply,
            answered: r.answer.is_some(),
            receipt_only: false,
        };
        let spawned = std::env::current_exe().and_then(|exe| {
            Command::new(exe)
                .args(["__agent-worker", r.id(), &id])
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        });
        match spawned {
            Ok(child) => {
                self.running.insert(
                    worker_key.to_owned(),
                    Running {
                        job,
                        child,
                        activity: Instant::now(),
                        stopping: None,
                    },
                );
            }
            Err(e) => {
                job.with_claim(false, |a| {
                    a.owner = None;
                    a.error = Some("AGENT_WORKER_FAILED".into());
                    Ok(())
                })?;
                return Err(e.into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn preflight_retry_is_bounded_and_cannot_repeat_a_possible_write() {
    let mut workers = Workers::default();
    let mut a = Attempt::new();
    a.stage = "blocked".into();
    a.updated -= 3;
    a.error = Some("AGENT_HOST_MISMATCH".into());
    assert!(!workers.retry_preflight(&a));
    a.error = Some("AGENT_HOST_TIMEOUT".into());
    workers.checked.insert(a.id.clone());
    assert!(workers.retry_preflight(&a));
    a.submitted = true;
    assert!(!workers.retry_preflight(&a));
    a.submitted = false;
    a.native_id = Some("receipt".into());
    assert!(!workers.retry_preflight(&a));
    a.native_id = None;
    workers.retried.insert(a.id.clone());
    assert!(!workers.retry_preflight(&a));
}

#[cfg(test)]
#[test]
fn desktop_deferral_respects_age_and_never_resets_submission_or_stop() {
    let mut a = Attempt::new();
    a.error = Some("AGENT_HOST_PAUSED".into());
    for (age, delay) in [(1, 5), (40, 15), (140, 30), (3600, 60)] {
        a.updated = 100 + age;
        assert!(!Workers::desktop_due(&a, 100, a.updated + delay - 1));
        assert!(Workers::desktop_due(&a, 100, a.updated + delay));
    }
    a.submitted = true;
    a.stage = "submitting".into();
    assert!(Workers::desktop_due(&a, 100, a.updated + 60));
    assert!(a.submitted);
    a.error = Some("AGENT_HOST_TIMEOUT".into());
    // Interruptions after the durable press marker may only inspect the
    // existing attempt, including after a second transient read failure.
    assert!(Workers::desktop_due(&a, 100, u64::MAX));
    a.error = Some("AGENT_OBSERVATION_BUSY".into());
    assert!(Workers::desktop_due(&a, 100, u64::MAX));
    a.stage = "running".into();
    assert!(Workers::desktop_due(&a, 100, u64::MAX));
    a.error = Some("AGENT_HOST_PAUSED".into());
    for stage in ["pending_approval", "stopped", "completed"] {
        a.stage = stage.into();
        assert!(!Workers::desktop_due(&a, 100, u64::MAX));
    }
    a.stage = "blocked".into();
    for code in [
        "AGENT_ACCESS_REQUIRED",
        "AGENT_HOST_APPROVAL",
        "AGENT_OUTCOME_UNCERTAIN",
        "AGENT_HOST_STOPPED",
        "AGENT_HOST_PERMISSION_REQUIRED",
    ] {
        a.error = Some(code.into());
        assert!(!Workers::desktop_due(&a, 100, u64::MAX));
    }
}

#[test]
fn deferral_requires_an_observable_question_on_its_original_host() {
    use super::{endpoint::Host, store::uuid};

    let mut a = Attempt::new();
    let mut job = Job {
        id: uuid(),
        attempt: a.id.clone(),
        target: Binding {
            host: serde_json::from_value(serde_json::json!({
                "gemini": {"project":uuid(), "pid":10, "helper":11, "trajectory":vec![1u8;32]}
            }))
            .unwrap(),
            thread: uuid(),
            cwd: "/fixture".into(),
            project: "/fixture".into(),
            account: "local".into(),
        },
        reply: false,
        answered: false,
        receipt_only: false,
    };
    a.stage = "running".into();
    assert!(!job.can_defer(&a));
    a.submitted = true;
    assert!(job.can_defer(&a)); // A live window has no native queue or turn ID.
    for stage in [
        "submitting",
        "queued",
        "stopped",
        "pending_approval",
        "completed",
    ] {
        a.stage = stage.into();
        assert!(!job.can_defer(&a));
    }
    a.stage = "running".into();
    job.target.host = Host::Codex;
    assert!(!job.can_defer(&a));
    a.native_id = Some(uuid());
    assert!(job.can_defer(&a));
    a.error = Some("AGENT_SHUTDOWN_UNCERTAIN".into());
    assert!(!job.can_defer(&a));
    a.error = None;
    a.observation = Some(([0; 32], 0));
    assert!(!job.can_defer(&a));
    a.observation = None;
    job.reply = true;
    assert!(!job.can_defer(&a));
    job.reply = false;
    job.attempt = uuid();
    assert!(!job.can_defer(&a));
}
