//! The daemon issues a durable attempt before spawning a worker. Only that
//! attempt may submit. Queue and turn observations survive cancellation.
use super::{
    host::{self, Journal},
    mailbox, polling,
    store::{Attempt, Record, Registry, denied, lock, now, parse, records, stale},
};
use crate::{Error, Result, daemon};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Job {
    id: String,
    attempt: String,
    thread: String,
    reply: bool,
}
impl Job {
    fn with_claim<T>(
        &self,
        require_live: bool,
        apply: impl FnOnce(&mut Attempt) -> Result<T>,
    ) -> Result<T> {
        let _directory = lock("registry")?;
        let _request = lock(&self.id)?;
        let mut r = Record::get(&self.id)?;
        if require_live && (r.direction() != Some(self.reply) || !Registry::load()?.authorized(&r))
        {
            return Err(denied());
        }
        let attempt = r
            .slot(self.reply)
            .as_mut()
            .filter(|a| a.id == self.attempt)
            .ok_or_else(stale)?;
        let outcome = apply(attempt)?;
        attempt.updated = now();
        r.save()?;
        Ok(outcome)
    }
    fn live(&self) -> Result<Record> {
        let r = Record::get(&self.id)?;
        let a = r.attempt(self.reply).ok_or_else(stale)?;
        if a.id != self.attempt
            || a.owner != Some(std::process::id())
            || a.stopped()
            || r.direction() != Some(self.reply)
            || !Registry::load()?.authorized(&r)
        {
            return Err(denied());
        }
        Ok(r)
    }
}
impl Journal for Job {
    fn lock(&self) -> Result<File> {
        lock(&format!("destination-{}", parse(&self.thread)?))
    }
    fn check(&self) -> Result<()> {
        daemon::worker_parent()?;
        self.live()?;
        Ok(())
    }
    fn eligible(&self, attempt: &str, body: &str) -> bool {
        let Ok(reg) = Registry::load() else {
            return false;
        };
        let Ok(rows) = records() else { return false };
        rows.into_iter().flatten().any(|r| {
            let Some(reply) = r.direction() else {
                return false;
            };
            r.endpoint(reply).is_some_and(|b| b.thread == self.thread)
                && r.attempt(reply)
                    .is_some_and(|a| a.id == attempt && a.submitted && !a.stopped())
                && reg.authorized(&r)
                && r.body(reply) == body
        })
    }
    fn record(&self, stage: &str, native: Option<&str>, turn: Option<&str>) -> Result<()> {
        self.with_claim(stage == "submitting", |a| {
            if a.owner != Some(std::process::id()) {
                return Err(stale());
            }
            if native.zip(a.native_id.as_deref()).is_some_and(|(new,old)|new!=old)
                || turn.zip(a.turn_id.as_deref()).is_some_and(|(new,old)|new!=old) {
                return Err(Error::new(5, "AGENT_OUTCOME_UNCERTAIN", "The host reported a different item for this attempt. Inspect the original conversation."));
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
fn run_job(job: &Job) -> Result<()> {
    let r = job.live()?;
    if let Some(route) = &r.route {
        let refreshed = mailbox::check(&route.resolve()?, &r.exchange, &route.device)?;
        polling::import(route, refreshed)?;
    }
    let r = job.live()?;
    let target = r.endpoint(job.reply).ok_or_else(stale)?;
    host::deliver(
        host::Delivery {
            thread: &target.thread,
            cwd: &target.cwd,
            account: &target.account,
            attempt: &job.attempt,
            body: &r.body(job.reply),
            submitted: r.attempt(job.reply).is_some_and(|a| a.submitted),
        },
        job,
    )
}
pub fn worker(id: &str, attempt: &str) -> Result<()> {
    let id = parse(id)?;
    let attempt = parse(attempt)?;
    let parent = daemon::worker_parent()?.as_raw_pid();
    let _lease = lock(&format!("attempt-{attempt}"))?;
    let r = Record::get(&id)?;
    let reply = r.direction().ok_or_else(stale)?;
    let thread = r.endpoint(reply).ok_or_else(stale)?.thread.clone();
    let job = Job {
        id,
        attempt,
        thread,
        reply,
    };
    job.with_claim(true, |a| {
        if a.owner != u32::try_from(parent).ok() {
            return Err(stale());
        }
        a.owner = Some(std::process::id());
        Ok(())
    })?;
    let result = run_job(&job);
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
            if a.error.is_some() && a.stage == "claimed" {
                a.stage = "blocked".into();
            }
        }
        Ok(())
    })?;
    result
}

struct Running {
    job: Job,
    child: Child,
    started: Instant,
}
#[derive(Default)]
pub(super) struct Workers {
    running: BTreeMap<String, Running>,
    // Reconcile interrupted submissions once at startup. Follow new
    // evidence or a live host handoff without submitting a second item.
    checked: BTreeSet<String>,
}
impl Workers {
    pub fn count(&self) -> usize {
        self.running.len()
    }
    pub fn reap(&mut self, stop: bool) -> usize {
        self.running.retain(|_, w| {
            if matches!(w.child.try_wait(), Ok(Some(_))) {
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
                        if a.submitted {
                            "AGENT_OUTCOME_UNCERTAIN"
                        } else {
                            "AGENT_WORKER_FAILED"
                        }
                        .into(),
                    );
                    Ok(())
                });
                return false;
            }
            let age = w.started.elapsed();
            if age > Duration::from_secs(130) {
                let _ = w.child.kill();
            } else if stop || age > Duration::from_secs(125) {
                let _ = kill(Pid::from_raw(w.child.id().cast_signed()), Signal::SIGTERM);
            }
            true
        });
        self.running.len()
    }
    pub fn admit(&mut self, r: &Record, rows: &[Record], network: &polling::Poller) -> Result<()> {
        if self.running.len() >= 4 {
            return Ok(());
        }
        let Some(reply) = r.direction() else {
            return Ok(());
        };
        let target = r.endpoint(reply).ok_or_else(stale)?;
        if self.running.contains_key(&target.thread) {
            return Ok(());
        }
        if let Some(a) = r.attempt(reply) {
            if a.stopped() {
                return Ok(());
            }
            if let Some(pid) = a.owner {
                if kill(Pid::from_raw(pid.cast_signed()), None).is_ok() {
                    return Ok(());
                }
            } else if !a.retry {
                let startup = !self.checked.contains(&a.id)
                    && (a.submitted || a.error.as_deref() == Some("AGENT_WORKER_FAILED"));
                let observing = a.error.is_none()
                    && matches!(a.stage.as_str(), "queued" | "running")
                    && now().saturating_sub(a.updated) >= 30;
                if !startup && !observing && !network.reconnected(r, a) {
                    return Ok(());
                }
            }
        }
        if rows.iter().any(|other| {
            [false, true].iter().any(|&side| {
                other
                    .endpoint(side)
                    .is_some_and(|p| p.thread == target.thread)
                    && other.attempt(side).is_some_and(|a| {
                        a.error.as_deref() == Some("AGENT_SHUTDOWN_UNCERTAIN")
                            || a.owner.is_some_and(|pid| {
                                kill(Pid::from_raw(pid.cast_signed()), None).is_ok()
                            })
                    })
            })
        }) {
            return Ok(());
        }
        let owner = std::process::id();
        let id = {
            let _reg = lock("registry")?;
            let _req = lock(r.id())?;
            let mut fresh = Record::get(r.id())?;
            if &fresh != r || !Registry::load()?.authorized(&fresh) {
                return Ok(());
            }
            let a = fresh.slot(reply).get_or_insert_with(Attempt::new);
            a.owner = Some(owner);
            a.updated = now();
            a.retry = false;
            a.error = None;
            let id = a.id.clone();
            fresh.save()?;
            id
        };
        self.checked.insert(id.clone());
        let job = Job {
            id: r.id().into(),
            attempt: id.clone(),
            thread: target.thread.clone(),
            reply,
        };
        let spawned = Command::new(std::env::current_exe()?)
            .args(["__agent-worker", r.id(), &id])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Ok(child) => {
                self.running.insert(
                    target.thread.clone(),
                    Running {
                        job,
                        child,
                        started: Instant::now(),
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
