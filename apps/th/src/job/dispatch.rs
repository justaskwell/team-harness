//! The existing daemon takes a single slot. Only a confirmation can queue
//! an attempt. A provider with an unknown outcome never gets another turn.
use super::{
    Error, History, Job, Result, State, Value, Workspace, conflict, digest, managed, missing, now,
    store, valid,
};
use crate::{daemon, workspace};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

fn unavailable() -> Error {
    Error::new(
        5,
        "JOB_ADMISSION_PENDING",
        "Check the original job and daemon. Confirm that same review only if queued.",
    )
}
pub(super) fn submit(w: &Workspace, review: &str) -> Result<Value> {
    let mut j = store::reviewed(w, review)?;
    {
        let guard = store::lock()?;
        j = store::get(&j.input.id, Some(&guard))?
            .filter(|j| j.in_workspace(w) && j.review_id == review)
            .ok_or_else(missing)?;
        if !matches!(j.state, State::Reviewed | State::Queued) {
            return Ok(j.view("job.submit"));
        }
        // Service discovery can block. Check the audience and deadline after
        // the round trip, before recording the grant.
        let service = daemon::query("status").ok();
        j.input.check_reader(w)?;
        if j.expires_at <= now() {
            return Err(conflict());
        }
        if service.is_none_or(|s| {
            s["running_version"] != crate::cli::VERSION
                || s["job_protocol"] != 1
                || j.input.remote_control.is_some() && s["claude_remote_control"] != true
        }) {
            return Err(Error::new(
                4,
                "JOB_SERVICE_REQUIRED",
                "Start the matching managed user service and check its version.",
            ));
        }
        j.queue_confirmed()?;
    }
    let id = &j.input.id;
    let accepted = daemon::query(&format!("job {id}")).is_ok_and(|r| r["admitted"] == true);
    let live = store::get(id, None)?
        .filter(|row| row.in_workspace(w) && row.review_id == review)
        .ok_or_else(missing)?;
    if !accepted && live.state == State::Queued {
        return Err(unavailable().data(live.view("job.submit")));
    }
    Ok(live.view("job.submit"))
}
#[derive(Default)]
pub(crate) struct Lane {
    worker: Option<thread::JoinHandle<()>>,
}
impl Lane {
    pub(crate) fn active(&self) -> usize {
        usize::from(self.worker.as_ref().is_some_and(|h| !h.is_finished()))
    }
    pub(crate) fn admit(&mut self, id: &str, stop: &Arc<AtomicBool>) -> bool {
        if !valid(id) || self.active() != 0 || stop.load(Ordering::Acquire) {
            return false;
        }
        let stop = stop.clone();
        let id = id.to_owned();
        self.worker = thread::Builder::new()
            .name("th-review".into())
            .spawn(move || {
                let _ = perform(&id, &stop);
            })
            .ok();
        self.worker.is_some()
    }
}

fn perform(id: &str, stop: &AtomicBool) -> Result<()> {
    let (mut job, _lease) = {
        let lock = store::lock()?;
        let mut j = store::get(id, Some(&lock))?.ok_or_else(missing)?;
        if j.state != State::Queued {
            return Ok(());
        }
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if j.expires_at <= now() {
            return j.change(State::Blocked, Some("JOB_EXPIRED".into()));
        }
        let lease = store::claim(id)?;
        j.change(State::Running, None)?;
        (j, lease)
    };
    if job.input.remote_control.is_some() {
        return super::claude::perform(&job, stop);
    }
    let token = job.review_id.clone();
    let check = |admission: Option<&std::fs::File>| -> Result<Job> {
        store::get(id, admission)?
            .filter(|x| {
                x.review_id == token
                    && matches!(x.state, State::Running | State::Cancelling)
                    && x.input == job.input
                    && x.authority == job.authority
                    && x.root == job.root
                    && x.local_id == job.local_id
            })
            .ok_or_else(conflict)
    };
    let mut sent = false;
    let outcome = managed::run(
        &job.input,
        job.authority.as_ref().ok_or_else(conflict)?.codex()?,
        |session, directory| {
            let w = workspace::scheduled_by_id(&job.local_id)?;
            let _guard = w.read_locked()?;
            let lock = store::lock()?;
            let mut current = check(Some(&lock))?;
            if !current.in_workspace(&w)
                || current.state != State::Running
                || current.expires_at <= now()
                || stop.load(Ordering::Acquire)
            {
                return Err(conflict());
            }
            if current.input.history == History::Native {
                current.session = Some(session.to_owned());
                current.codex_directory = directory;
            }
            current.change(State::Running, None)?;
            sent = true;
            Ok(())
        },
        || {
            stop.load(Ordering::Acquire)
                || check(None).ok().is_none_or(|x| x.state != State::Running)
        },
    );
    let lock = store::lock()?;
    let live = check(Some(&lock))?;
    let cancelled = live.state == State::Cancelling;
    job = live;
    match outcome {
        Ok(reply) => {
            job.output_digest = Some(digest(reply.text.as_bytes()));
            job.result = Some(reply.text);
            job.usage = reply.usage;
            job.change(
                State::Completed,
                cancelled.then(|| "JOB_COMPLETED_BEFORE_STOP".into()),
            )
        }
        Err(e) => {
            let state = if e.code == "JOB_INTERRUPTED" || (!sent && cancelled) {
                State::Cancelled
            } else if sent {
                State::Uncertain
            } else {
                State::Blocked
            };
            job.change(state, Some(e.code))
        }
    }
}
