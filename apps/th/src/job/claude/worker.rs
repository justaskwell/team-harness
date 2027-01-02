//! Keep one native writer. Commands are durable intents, never an instruction
//! to restart a dead worker. Every submit is guarded again at the PTY boundary.
use super::{
    Error, Job, Live, PathBuf, Phase, Result, State, Value, authority, conflict, digest, events,
    events::Snapshot, json, not_ready, now, prompt, store, terminal::Terminal, title,
};
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

fn failure(code: &str) -> Error {
    Error::new(
        4,
        code,
        "Check the original Claude session and receipt. Do not replay an uncertain input.",
    )
}
fn stale() -> Error {
    failure("JOB_CLAUDE_UNVERIFIED")
}

#[derive(Default)]
struct HistoryFile {
    key: Option<(u64, u64)>,
    bytes: Vec<u8>,
}
impl HistoryFile {
    fn read(&mut self, path: &Path) -> Result<bool> {
        const MAX: u64 = 8 * 1024 * 1024;
        let parent = path.parent().ok_or_else(stale)?;
        match parent.canonicalize() {
            Ok(actual) if actual.as_os_str() == parent.as_os_str() => (),
            Err(e) if e.kind() == ErrorKind::NotFound && self.key.is_none() => return Ok(false),
            _ => return Err(stale()),
        }
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                    .bits()
                    .cast_signed(),
            )
            .open(path)
        {
            Ok(history_file) => history_file,
            Err(e) if e.kind() == ErrorKind::NotFound && self.key.is_none() => return Ok(false),
            _ => return Err(stale()),
        };
        let m = file.metadata()?;
        let key = (m.dev(), m.ino());
        if !m.is_file()
            || m.nlink() != 1
            || m.uid() != rustix::process::geteuid().as_raw()
            || m.mode() & 0o777 != 0o600
            || m.len() > MAX
            || self.key.is_some_and(|prev| prev != key)
        {
            return Err(stale());
        }
        let mut buf = Vec::new();
        file.take(MAX + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX || !buf.starts_with(&self.bytes) {
            return Err(stale());
        }
        let current = path.symlink_metadata().map_err(|_| stale())?;
        if current.dev() != key.0
            || current.ino() != key.1
            || current.nlink() != 1
            || path.canonicalize()?.as_os_str() != path.as_os_str()
        {
            return Err(stale());
        }
        self.key = Some(key);
        self.bytes = buf;
        Ok(self.bytes.ends_with(b"\n"))
    }
}
struct Run<'a> {
    job: &'a Job,
    id: String,
    path: PathBuf,
    stop: &'a AtomicBool,
    end: Instant,
    history: HistoryFile,
    sent: Vec<(usize, String)>,
    interrupted: Option<usize>,
}
impl Run<'_> {
    fn current(&self, lock: Option<&File>) -> Result<Job> {
        let job_row = store::get(&self.job.input.id, lock)?
            .filter(|job_row| {
                job_row.review_id == self.job.review_id
                    && matches!(job_row.state, State::Running | State::Cancelling)
                    && job_row
                        .session
                        .as_ref()
                        .is_none_or(|snapshot| *snapshot == self.id)
            })
            .ok_or_else(conflict)?;
        Ok(job_row)
    }
    fn allowed(&self, job_row: &Job) -> Result<()> {
        if job_row.state != State::Running || self.stop.load(Ordering::Acquire) {
            return Err(failure("JOB_INTERRUPTED"));
        }
        if job_row.expires_at <= now()
            || Instant::now() >= self.end
            || job_row
                .live
                .as_ref()
                .is_some_and(|live| live.deadline <= now())
        {
            return Err(failure("JOB_TIMEOUT"));
        }
        Ok(())
    }
    fn inspect(&mut self, pid: u32) -> Result<Option<(Snapshot, String)>> {
        let (options, binding) = self.job.claude()?;
        if !self.history.read(&self.path)? {
            return Ok(None);
        }
        let Some(snapshot) = events::inspect(
            &self.history.bytes,
            &self.id,
            &options.project,
            &binding.account_key,
        )?
        else {
            return Ok(None);
        };
        let status = authority::verify_live(
            &self.job.input,
            &options.project,
            &self.id,
            pid,
            binding,
            &snapshot.remote_digest,
        )?;
        if !matches!(status.as_str(), "idle" | "busy") {
            return Err(failure("JOB_CLAUDE_ATTENTION_REQUIRED"));
        }
        validate_turns(&snapshot, &self.sent, options.max_turns)?;
        Ok(Some((snapshot, status)))
    }
    fn send(&mut self, terminal: &mut Terminal, instruction: &str, live: &Live) -> Result<()> {
        let pid = terminal.pid();
        let original = self.history.bytes.len();
        let target = live.turn + 1;
        let remote = live.remote_digest.clone();
        let workspace = crate::workspace::scheduled_by_id(&self.job.local_id)?;
        let _guard = workspace.read_locked()?;
        if !self.job.in_workspace(&workspace) {
            return Err(conflict());
        }
        // Revalidate after staging the line, immediately before submitting.
        let check = |run: &mut Self, guard: Option<&File>| -> Result<()> {
            let (snapshot, status) = run.inspect(pid)?.ok_or_else(stale)?;
            let job_row = run.current(guard)?;
            run.allowed(&job_row)?;
            if job_row.live.as_ref() != Some(live)
                || status != "idle"
                || snapshot.queued != 0
                || snapshot.turns.len() != target - 1
                || Some(snapshot.remote_digest) != remote
                || run.history.bytes.len() != original
            {
                return Err(stale());
            }
            Ok(())
        };
        check(self, None)?;
        self.sent.push((target, digest(instruction.as_bytes())));
        let mut admission = None;
        terminal.send(instruction, || {
            admission = Some(store::lock()?);
            check(self, admission.as_ref())
        })
    }
    fn stop_turn(
        &mut self,
        terminal: &mut Terminal,
        job_row: &Job,
        turn: usize,
        expected: usize,
    ) -> Result<()> {
        let Some((next, state)) = self.inspect(terminal.pid())? else {
            return Ok(());
        };
        if self.history.bytes.len() == expected && next.turns.len() == turn && state == "busy" {
            self.allowed(job_row)?;
            terminal.interrupt(turn)?;
            self.interrupted = Some(turn);
        }
        Ok(())
    }

    fn awaiting_input(&self, live: &mut Live, change: Instant) -> Result<bool> {
        let awaiting = self.sent.last().is_some_and(|(n, _)| *n > live.turn);
        if awaiting {
            if change.elapsed() > Duration::from_secs(18) {
                return Err(failure("JOB_INPUT_UNCONFIRMED"));
            }
            live.phase = Phase::Sending;
        }
        Ok(awaiting)
    }
    // A terminal answer may race cancellation. Preserve it only after
    // re-reading the exact history once the writer has gone away.
    fn reconcile(
        &mut self,
        result: Result<(String, Option<Value>)>,
    ) -> Result<(String, Option<Value>)> {
        let interrupted = result.as_ref().is_err_and(|e| e.code == "JOB_INTERRUPTED");
        if result.is_err() && !interrupted {
            return result;
        }
        let (options, binding) = self.job.claude()?;
        let lock = store::lock()?;
        let mut current = self.current(Some(&lock))?;
        let live = current.live.as_mut().ok_or_else(stale)?;
        if live.remote_digest.is_none() && interrupted {
            return result;
        }
        if !self.history.read(&self.path)? {
            return Err(stale());
        }
        let snapshot = events::inspect(
            &self.history.bytes,
            &self.id,
            &options.project,
            &binding.account_key,
        )?
        .ok_or_else(stale)?;
        validate_turns(&snapshot, &self.sent, options.max_turns)?;
        if interrupted {
            if Some(&snapshot.remote_digest) != live.remote_digest.as_ref() {
                return Err(stale());
            }
            observe(live, &snapshot, true);
            live.pending = None;
            current.save()?;
        }
        let live = current.live.as_ref().ok_or_else(stale)?;
        verify_snapshot(live, &snapshot, &prompt(&self.job.input), options.max_turns)?;
        if snapshot.queued != 0 {
            return Err(failure("JOB_INPUT_UNCONFIRMED"));
        }
        if interrupted
            && (snapshot.turns.len() != options.max_turns
                || snapshot
                    .turns
                    .last()
                    .is_none_or(|last| last.answer.is_none()))
        {
            return result;
        }
        let last = snapshot.turns.last().ok_or_else(stale)?;
        let text = last.answer.as_ref().ok_or_else(stale)?;
        if snapshot.turns.len() != options.max_turns
            || last.interrupted
            || text.len() > 60000
            || result
                .as_ref()
                .is_ok_and(|(answer, usage)| answer != text || usage != &last.usage)
        {
            return Err(stale());
        }
        Ok((text.clone(), last.usage.clone()))
    }
    fn monitor(&mut self, terminal: &mut Terminal) -> Result<(String, Option<Value>)> {
        let (options, _) = self.job.claude()?;
        let boot = Instant::now();
        let mut last_change = boot;
        let mut prior = (0, String::new());
        let mut last_write = boot;
        loop {
            thread::sleep(Duration::from_millis(180));
            self.allowed(&self.current(None)?)?;
            if !terminal.alive()? {
                return Err(failure("JOB_CLAUDE_EXITED"));
            }
            let Some((snapshot, status)) = self.inspect(terminal.pid())? else {
                if self.history.key.is_some()
                    && self.history.bytes.ends_with(b"\n")
                    && !self.sent.is_empty()
                {
                    return Err(stale());
                }
                if last_change.elapsed() > Duration::from_secs(35) {
                    return Err(failure("JOB_CONNECTION_UNVERIFIED"));
                }
                continue;
            };
            let seen = (self.history.bytes.len(), status.clone());
            if seen != prior {
                prior = seen;
                last_change = Instant::now();
            }
            let settled = status == "idle"
                && last_change.elapsed() >= Duration::from_millis(650)
                && snapshot.queued == 0;
            let lock = store::lock()?;
            let mut job_row = self.current(Some(&lock))?;
            self.allowed(&job_row)?;
            let mut live = job_row.live.clone().ok_or_else(conflict)?;
            if live.pid != terminal.pid()
                || live
                    .remote_digest
                    .as_ref()
                    .is_some_and(|k| *k != snapshot.remote_digest)
            {
                return Err(stale());
            }
            live.remote_digest = Some(snapshot.remote_digest.clone());
            let before = live.turn;
            observe(&mut live, &snapshot, settled);
            let awaiting = self.awaiting_input(&mut live, last_change)?;
            if let Some(text) = next_input(&mut live, &self.job.input, settled, before, awaiting)? {
                live.phase = Phase::Sending;
                job_row.live = Some(live.clone());
                job_row.change(State::Running, None)?;
                drop(lock);
                self.send(terminal, &text, &live)?;
                last_change = Instant::now();
                continue;
            }
            if job_row.live.as_ref() != Some(&live)
                || last_write.elapsed() >= Duration::from_secs(5)
            {
                job_row.live = Some(live.clone());
                job_row.change(State::Running, None)?;
                last_write = Instant::now();
            }
            if live.phase == Phase::Stopping
                && self.interrupted != Some(live.turn)
                && status == "busy"
                && live.queued == 0
            {
                self.stop_turn(terminal, &job_row, live.turn, prior.0)?;
            }
            if live.turn == options.max_turns && settled {
                if live.phase == Phase::Interrupted {
                    return Err(failure("JOB_INTERRUPTED"));
                }
                if let Some(last) = snapshot.turns.last()
                    && let Some(result) = &last.answer
                {
                    if result.len() > 60000 {
                        return Err(failure("JOB_RESULT_TOO_LARGE"));
                    }
                    return Ok((result.clone(), last.usage.clone()));
                }
            }
        }
    }
}

// An opted-in viewer can select the exact session before the first byte of
// the task is sent. Neither a timer nor a viewer connection supplies consent.
fn next_input(
    live: &mut Live,
    req: &super::Request,
    settled: bool,
    previous: usize,
    awaiting: bool,
) -> Result<Option<String>> {
    let options = req.remote_control.as_ref().ok_or_else(conflict)?;
    if let Some(text) = live.pending.take() {
        if !settled
            || live.turn != previous
            || !matches!(live.phase, Phase::Answered | Phase::Interrupted)
            || awaiting
        {
            return Err(stale());
        }
        return Ok(Some(text));
    }
    if live.turn == 0 && !awaiting && settled {
        if options.wait_for_start && !live.start_requested {
            live.phase = Phase::Ready;
        } else {
            return Ok(Some(prompt(req)));
        }
    }
    Ok(None)
}

fn validate_turns(snapshot: &Snapshot, sent: &[(usize, String)], max: usize) -> Result<()> {
    if snapshot.turns.len() > max || snapshot.queued > max - snapshot.turns.len() {
        return Err(failure("JOB_TURN_LIMIT"));
    }
    for (i, turn) in snapshot.turns.iter().enumerate() {
        match sent.iter().find(|(n, _)| *n == i + 1) {
            Some((_, hash))
                if turn.origin == "typed" && digest(turn.prompt.as_bytes()) == *hash => {}
            None if i > 0 && turn.origin == "queued" => (),
            _ => return Err(failure("JOB_INPUT_UNCONFIRMED")),
        }
    }
    Ok(())
}

fn observe(live: &mut Live, snapshot: &Snapshot, settled: bool) {
    live.turn = snapshot.turns.len();
    live.queued = snapshot.queued;
    live.interrupted = snapshot
        .turns
        .iter()
        .enumerate()
        .filter_map(|(i, terminal)| terminal.interrupted.then_some(i + 1))
        .collect();
    let Some(last) = snapshot.turns.last() else {
        return;
    };
    live.origin = Some(last.origin.clone());
    live.answer_digest = last.answer.as_ref().map(|text| digest(text.as_bytes()));
    live.phase = if last.interrupted || last.answer.is_some() {
        if !settled {
            Phase::Settling
        } else if last.interrupted {
            Phase::Interrupted
        } else {
            Phase::Answered
        }
    } else if live.stop == Some(live.turn) {
        Phase::Stopping
    } else {
        Phase::Generating
    }
}

fn verify_snapshot(live: &Live, snapshot: &Snapshot, first: &str, max: usize) -> Result<()> {
    let mut sent = vec![(1, digest(first.as_bytes()))];
    for c in &live.corrections {
        sent.push((c.turn + 1, c.hash.clone()));
    }
    validate_turns(snapshot, &sent, max)?;
    let mut seen = Live::new(live.pid, live.deadline);
    observe(&mut seen, snapshot, false);
    if live.remote_digest.as_ref() != Some(&snapshot.remote_digest)
        || live.turn != seen.turn
        || live.queued != seen.queued
        || live.interrupted != seen.interrupted
        || live.origin != seen.origin
        || live.answer_digest != seen.answer_digest
    {
        return Err(stale());
    }
    Ok(())
}

pub(in crate::job) fn perform(job: &Job, stop: &AtomicBool) -> Result<()> {
    let id = uuid::Uuid::new_v4().to_string();
    let req = &job.input;
    let end = Instant::now() + Duration::from_secs(req.timeout);
    let deadline =
        (now() + i64::try_from(req.timeout).map_err(|_| conflict())?).min(job.expires_at);
    let mut started = false;
    let mut run = Run {
        job,
        id,
        path: PathBuf::new(),
        stop,
        end,
        history: HistoryFile::default(),
        sent: vec![],
        interrupted: None,
    };
    let result = (|| {
        let (options, binding) = job.claude()?;
        if *binding != authority::probe(req, &options.project)? {
            return Err(conflict());
        }
        run.path = authority::transcript(req, &options.project, &run.id)?;
        if run.path.try_exists()? {
            return Err(conflict());
        }
        let mut cmd = authority::command(req, &options.project, &run.id, &title(&run.id))?;
        let mut terminal = {
            let workspace = crate::workspace::scheduled_by_id(&job.local_id)?;
            let _guard = workspace.read_locked()?;
            let lock = store::lock()?;
            let mut job_row = run.current(Some(&lock))?;
            run.allowed(&job_row)?;
            if !job_row.in_workspace(&workspace) || job_row.session.is_some() {
                return Err(conflict());
            }
            let terminal = Terminal::start(&mut cmd)?;
            started = true;
            job_row.session = Some(run.id.clone());
            job_row.live = Some(Live::new(terminal.pid(), deadline));
            job_row.change(State::Running, None)?;
            terminal
        };
        let result = run.monitor(&mut terminal);
        terminal.close()?;
        run.reconcile(result)
    })();
    let lock = store::lock()?;
    let mut job_row = run.current(Some(&lock))?;
    let cancelled = job_row.state == State::Cancelling;
    if let Some(live) = job_row.live.as_mut() {
        live.pending = None;
        if !result
            .as_ref()
            .is_err_and(|e| e.code == "JOB_STOP_UNVERIFIED")
        {
            live.phase = Phase::Closed;
        }
    }
    match result {
        Ok((text, usage)) => {
            job_row.output_digest = Some(digest(text.as_bytes()));
            job_row.result = Some(text);
            job_row.usage = usage;
            job_row.change(
                State::Completed,
                cancelled.then(|| "JOB_COMPLETED_BEFORE_STOP".into()),
            )
        }
        Err(e) => {
            let state = if e.code == "JOB_INTERRUPTED" || (!started && cancelled) {
                State::Cancelled
            } else if started {
                State::Uncertain
            } else {
                State::Blocked
            };
            job_row.change(state, Some(e.code))
        }
    }
}

pub(in crate::job) fn verify_open(job_row: &Job, mut view: Value) -> Result<Value> {
    let (options, binding) = job_row.claude()?;
    let id = job_row.session.as_ref().ok_or_else(not_ready)?;
    let live = job_row.live.as_ref().ok_or_else(not_ready)?;
    if job_row.state != State::Running
        || now() >= live.deadline
        || now() >= job_row.expires_at
        || live.remote_digest.is_none()
    {
        return Err(not_ready());
    }
    let status = authority::verify_live(
        &job_row.input,
        &options.project,
        id,
        live.pid,
        binding,
        live.remote_digest.as_deref().ok_or_else(not_ready)?,
    )?;
    let mut history_file = HistoryFile::default();
    if !history_file.read(&authority::transcript(
        &job_row.input,
        &options.project,
        id,
    )?)? {
        return Err(stale());
    }
    let snapshot = events::inspect(
        &history_file.bytes,
        id,
        &options.project,
        &binding.account_key,
    )?
    .ok_or_else(stale)?;
    verify_snapshot(live, &snapshot, &prompt(&job_row.input), options.max_turns)?;
    if now() >= live.deadline
        || now() >= job_row.expires_at
        || store::get(&job_row.input.id, None)?.is_none_or(|job| {
            job.state != State::Running || job.receipt_digest != job_row.receipt_digest
        })
    {
        return Err(stale());
    }
    view["native"]["verified"] = json!(true);
    view["native"]["checked_at"] = json!(now());
    view["native"]["cli_state"] = json!(status);
    Ok(view)
}

#[cfg(test)]
mod tests;
