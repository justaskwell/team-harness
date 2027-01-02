use super::{Job, PathBuf, Result, State, Workspace, conflict, invalid, now, valid};
use crate::{daemon, workspace};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};
fn dir(create: bool) -> Result<PathBuf> {
    daemon::private_dir("jobs", create)
}
pub(super) fn lock() -> Result<File> {
    daemon::guard(&dir(true)?.join("admission.lock"))
}
pub(super) fn claim(id: &str) -> Result<File> {
    // Keep the claim after releasing the lock. Restoring an older review or
    // losing the worker does not make an attempt eligible for execution again.
    let folder = dir(true)?;
    let lease = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(folder.join(format!("{id}.lock")))
        .map_err(|_| conflict())?;
    lease.try_lock().map_err(|_| conflict())?;
    lease.sync_all()?;
    File::open(folder)?.sync_all()?;
    Ok(lease)
}

fn owner_lost(lease: &Path, state: State) -> Result<bool> {
    match state {
        State::Reviewed | State::Queued => daemon::private_file(lease),
        State::Running | State::Cancelling => {
            if !daemon::private_file(lease)? {
                return Ok(true);
            }
            match File::open(lease)?.try_lock() {
                Ok(()) => Ok(true),
                Err(TryLockError::WouldBlock) => Ok(false),
                Err(TryLockError::Error(e)) => Err(e.into()),
            }
        }
        _ => Ok(false),
    }
}

// A read can straddle creation of a claim and the following atomic receipt
// replacement. Only a suspicious pair needs to wait for the current writer.
fn admission_read(folder: &Path) -> Result<File> {
    let path = folder.join("admission.lock");
    crate::review::check(&path, false)?;
    let reader = File::open(path)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match reader.try_lock_shared() {
            Ok(()) => return Ok(reader),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(15));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(crate::Error::new(
                    4,
                    "BUSY",
                    "Job admission is changing. Check the same job again.",
                ));
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

pub(super) fn get(id: &str, admission: Option<&File>) -> Result<Option<Job>> {
    if !valid(id) {
        return Err(invalid());
    }
    let folder = dir(false)?;
    let path = folder.join(format!("{id}.json"));
    let lease = folder.join(format!("{id}.lock"));
    if !daemon::private_file(&path)? {
        if daemon::private_file(&lease)? {
            return Err(conflict());
        }
        return Ok(None);
    }
    let load = || -> Result<Job> {
        crate::review::check(&path, false)?;
        if path.metadata()?.len() > 512 * 1024 {
            return Err(conflict());
        }
        let j: Job = serde_json::from_slice(&fs::read(&path)?).map_err(|_| conflict())?;
        j.validate()?;
        if j.input.id != id {
            return Err(conflict());
        }
        Ok(j)
    };
    let mut j = load()?;
    if owner_lost(&lease, j.state)? {
        // The worker may have saved a newer receipt before releasing the
        // claim. Re-read once and leave both files untouched on inspection.
        let _reader = admission
            .is_none()
            .then(|| admission_read(&folder))
            .transpose()?;
        j = load()?;
        if owner_lost(&lease, j.state)? {
            j.state = State::Uncertain;
            j.reason = Some("JOB_OWNER_LOST".into());
        }
    }
    Ok(Some(j))
}

pub(super) fn list(w: &Workspace) -> Result<Vec<Job>> {
    let mut jobs = scan(w, None)?;
    jobs.sort_by(|a, b| a.input.id.cmp(&b.input.id));
    Ok(jobs)
}

// An exact confirmation only relies on the named receipt. A full inventory
// must still report unreadable records instead of silently omitting them.
pub(super) fn reviewed(w: &Workspace, token: &str) -> Result<Job> {
    let mut jobs = scan(w, Some(token))?;
    if jobs.len() > 1 {
        return Err(conflict());
    }
    jobs.pop().ok_or_else(super::missing)
}

fn scan(w: &Workspace, token: Option<&str>) -> Result<Vec<Job>> {
    let folder = dir(false)?;
    let mut jobs = vec![];
    let mut failure = None;
    if folder.try_exists()? {
        for entry in fs::read_dir(folder)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json")
                && let Some(id) = path.file_stem().and_then(|s| s.to_str())
            {
                match get(id, None) {
                    Ok(Some(job))
                        if job.in_workspace(w) && token.is_none_or(|t| t == job.review_id) =>
                    {
                        jobs.push(job);
                    }
                    Ok(_) => (),
                    Err(e) if token.is_some() && e.code == "JOB_CONFLICT" => failure = Some(e),
                    Err(e) => return Err(e),
                }
            }
        }
    }
    if jobs.is_empty()
        && let Some(e) = failure
    {
        return Err(e);
    }
    Ok(jobs)
}
pub(super) fn existing(new: &Job, admission: Option<&File>) -> Result<Option<Job>> {
    let j = get(&new.input.id, admission)?;
    if let Some(row) = &j
        && (row.input_digest != new.input_digest
            || row.local_id != new.local_id
            || row.root != new.root)
    {
        return Err(conflict());
    }
    Ok(j)
}
impl Job {
    pub(super) fn save(&mut self) -> Result<()> {
        self.receipt_digest = self.receipt_hash()?;
        self.validate()?;
        workspace::write(
            &dir(true)?.join(format!("{}.json", self.input.id)),
            &serde_json::to_vec(self)?,
        )
    }
    pub(super) fn change(&mut self, state: State, reason: Option<String>) -> Result<()> {
        self.observed_at = now();
        self.state = state;
        self.reason = reason;
        self.save()
    }
}
