use super::{Manager, dir, private_file, socket_path};
use crate::{Error, Result, agent, cli, schedule::Dispatcher, update, workspace};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    process::{self, Command, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

struct Owner {
    scheduler: Dispatcher,
    jobs: crate::job::Lane,
    // An inherited macOS PID may finish imminent schedules but must not
    // operate a desktop under the previous release's privacy identity.
    messages: Option<agent::Listener>,
    stop: Arc<AtomicBool>,
    gap: Value,
    installation: Option<std::path::PathBuf>,
    update_check: Option<thread::JoinHandle<Option<std::path::PathBuf>>>,
}
impl Owner {
    fn idle(&mut self) -> bool {
        self.jobs.active() == 0
            && self.scheduler.active() == 0
            && self.message_status()["active_workers"] == 0
    }
    fn message_status(&self) -> Value {
        self.messages.as_ref().map_or_else(
            || json!({"listener_ready":false,"active_workers":0,"routes":[],"blockers":["DAEMON_UPDATING"]}),
            agent::Listener::status,
        )
    }

    fn respond(&mut self, mut sock: UnixStream) -> Result<()> {
        // macOS can inherit O_NONBLOCK from the listening socket. A worker
        // may connect before writing its first byte.
        sock.set_nonblocking(false)?;
        let timeout = Some(Duration::from_millis(100));
        sock.set_read_timeout(timeout)?;
        sock.set_write_timeout(timeout)?;
        let mut line = String::new();
        (&sock).take(80).read_to_string(&mut line)?;
        if self.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some(id) = line.strip_prefix("job ") {
            let admitted = self.jobs.admit(id, &self.stop);
            sock.write_all(&serde_json::to_vec(&json!({"admitted":admitted}))?)?;
            return Ok(());
        }
        if let Some(id) = line.strip_prefix("agent ") {
            if id == "registry" || th_mailbox::valid_id(id) {
                if let Some(messages) = &self.messages {
                    messages.notify();
                }
                let ready = self.message_status()["listener_ready"] == true;
                sock.write_all(&serde_json::to_vec(&json!({"listener_ready":ready}))?)?;
            }
            return Ok(());
        }
        match line.as_str() {
            "status" => (),
            "reload" => self.scheduler.refresh(),
            _ => return Ok(()),
        }
        let state = self.scheduler.status();
        let listener = self.message_status();
        let active = self.jobs.active() as u64
            + state["active_workers"].as_u64().unwrap_or_default()
            + listener["active_workers"].as_u64().unwrap_or_default();
        let mut blockers = state["blockers"].as_array().cloned().unwrap_or_default();
        blockers.extend(
            listener["blockers"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
        sock.write_all(&serde_json::to_vec(&json!({"protocol":1,"job_protocol":1,"claude_remote_control":cfg!(target_os="macos"),"pid":process::id(),"running_version":cli::VERSION,
            "active_workers":active,"scheduler_ready":state["scheduler_ready"],"tasks":state["tasks"],"gap":self.gap,"blockers":blockers,
            "listener_ready":listener["listener_ready"],"routes":listener["routes"]}))?)?;
        Ok(())
    }
    fn check_version(&mut self, next: &mut Instant) -> Option<std::path::PathBuf> {
        if self
            .update_check
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
        {
            return self.update_check.take()?.join().ok().flatten();
        }
        if self.update_check.is_none() && Instant::now() >= *next {
            *next = Instant::now() + Duration::from_secs(5);
            if let Some(root) = self.installation.clone() {
                self.update_check = thread::Builder::new()
                    .name("th-version".into())
                    .spawn(move || update::handoff(&root))
                    .ok();
            }
        }
        None
    }
    fn drain(&mut self) -> usize {
        self.stop.store(true, Ordering::Release);
        if let Some(messages) = &self.messages {
            messages.notify();
        }
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            let remaining = self.jobs.active()
                + self.scheduler.active()
                + self.messages.as_ref().map_or(0, agent::Listener::active)
                + usize::from(self.update_check.as_ref().is_some_and(|c| !c.is_finished()));
            if remaining == 0 || Instant::now() >= until {
                return remaining;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

pub(super) fn drain_result(old: &Value) -> Value {
    let read = || -> Result<Value> {
        let path = dir(false)?.join("drained.json");
        if private_file(&path)? {
            let result: Value = serde_json::from_slice(&fs::read(path)?)?;
            if result["pid"] == old["pid"] {
                return Ok(result["unfinished_workers"].clone());
            }
        }
        Ok(Value::Null)
    };
    read().unwrap_or_default()
}

fn confirm_manager() -> Result<bool> {
    let m = Manager::new(Duration::from_secs(2))?;
    for _ in 0..10 {
        if m.observe()?.pid == Some(process::id()) {
            return Ok(m.backend == "launchd");
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(Error::new(
        4,
        "NOT_SUPERVISED",
        "Use th daemon start to run the user service.",
    ))
}

// The installed launchd definition has KeepAlive.SuccessfulExit=false.
// Return EX_TEMPFAIL only for a planned, drained update. launchd owns the
// next process. Its privacy identity starts at the current release path.
const RELAUNCH: u8 = 75;

fn inherited_pid(path: &std::path::Path, pid: u32) -> bool {
    // A previous client can exec this one in place. Its private drain
    // receipt is written immediately before exec. Ignore stale PID reuse.
    if !private_file(path).unwrap_or(false)
        || !fs::metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age < Duration::from_secs(60)))
    {
        return false;
    }
    fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .is_some_and(|r| r["pid"] == pid && r["unfinished_workers"] == 0)
}

#[derive(Debug, Eq, PartialEq)]
enum Exit {
    Stop,
    FailedDrain,
    Relaunch,
    Exec,
}

fn exit_mode(launchd: bool, upgrade: bool, requested: bool, remaining: usize) -> Exit {
    if requested || !upgrade {
        Exit::Stop
    } else if remaining != 0 {
        Exit::FailedDrain
    } else if launchd {
        Exit::Relaunch
    } else {
        Exit::Exec
    }
}

fn wait_for_request(sock: &UnixListener) -> Result<()> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 500_000_000,
    };
    if let Err(err) = poll(&mut [PollFd::new(sock, PollFlags::IN)], Some(&timeout))
        && err != rustix::io::Errno::INTR
    {
        return Err(std::io::Error::from(err).into());
    }
    Ok(())
}

pub fn serve() -> Result<ExitCode> {
    let home = dir(true)?;
    let _lease = workspace::lock(&home.join("owner.lock"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let requested = Arc::new(AtomicBool::new(false));
    for signum in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(signum, requested.clone())?;
        signal_hook::flag::register(signum, stop.clone())?;
    }
    let launchd = confirm_manager()?;
    let installation = update::release_root();
    let inherited = launchd
        && installation.is_some()
        && inherited_pid(&home.join("drained.json"), process::id());
    let path = socket_path()?;
    if path.try_exists()? {
        fs::remove_file(&path)?;
    }
    let sock = UnixListener::bind(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    sock.set_nonblocking(true)?;
    let last = home.join("last-active");
    let now = || chrono::Utc::now().to_rfc3339();
    let gap = if private_file(&last)? {
        let previous: chrono::DateTime<chrono::Utc> = fs::metadata(&last)?.modified()?.into();
        json!({"last_activity":previous.to_rfc3339(),"resumed_at":now(),"replay_missed_schedules":false})
    } else {
        Value::Null
    };
    let mut owner = Owner {
        scheduler: Dispatcher::new(),
        jobs: crate::job::Lane::default(),
        messages: (!inherited)
            .then(|| agent::Listener::new(stop.clone()))
            .transpose()?,
        stop: stop.clone(),
        gap,
        // On macOS the executable path can follow a later change of the
        // current symlink. Pin the verified installation at service startup.
        installation,
        update_check: None,
    };
    workspace::write(&last, now().as_bytes())?;
    let heartbeat_file = fs::File::open(&last)?;
    let mut heartbeat = Instant::now() + Duration::from_secs(15);
    let mut next_check = Instant::now();
    let mut new_client = None;
    while !stop.load(Ordering::Acquire) {
        if Instant::now() >= heartbeat {
            // A missed heartbeat is diagnostic only. Avoid two durable
            // writes and a rename every 15 seconds on an otherwise idle user.
            heartbeat_file.set_modified(std::time::SystemTime::now())?;
            heartbeat = Instant::now() + Duration::from_secs(15);
        }
        if owner.idle()
            && (inherited || {
                new_client = owner.check_version(&mut next_check);
                new_client.is_some()
            })
            && (!launchd || owner.scheduler.has_relaunch_window())
            && owner
                .messages
                .as_ref()
                .is_none_or(|m| m.stop_if_idle(&stop))
        {
            break;
        }
        match sock.accept() {
            Ok((stream, _)) => {
                let _ = owner.respond(stream);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                wait_for_request(&sock)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
        if !stop.load(Ordering::Acquire) {
            owner.scheduler.tick();
        }
    }
    drop(sock);
    let _ = fs::remove_file(path);
    let remaining = owner.drain();
    let exit = exit_mode(
        launchd,
        inherited || new_client.is_some(),
        requested.load(Ordering::Acquire),
        remaining,
    );
    workspace::write(
        &home.join("drained.json"),
        &serde_json::to_vec(&json!({"pid":process::id(),"unfinished_workers":remaining,
            "relaunch_for_update":exit == Exit::Relaunch}))?,
    )?;
    workspace::write(&last, now().as_bytes())?;
    if requested.load(Ordering::Acquire) {
        return Ok(ExitCode::SUCCESS);
    }
    match (exit, new_client) {
        (Exit::FailedDrain, _) => Ok(ExitCode::FAILURE),
        (Exit::Relaunch, _) => Ok(ExitCode::from(RELAUNCH)),
        (Exit::Exec, Some(bin)) => Err(Command::new(bin).arg("__daemon").exec().into()),
        _ => Ok(ExitCode::SUCCESS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_pid_is_reserved_for_drained_launchd_updates() {
        assert_eq!(exit_mode(true, true, false, 0), Exit::Relaunch);
        assert_eq!(exit_mode(false, true, false, 0), Exit::Exec);
        assert_ne!(RELAUNCH, 0);
        for mac in [false, true] {
            assert_eq!(exit_mode(mac, true, true, 0), Exit::Stop);
            assert_eq!(exit_mode(mac, false, false, 0), Exit::Stop);
            assert_eq!(exit_mode(mac, true, false, 1), Exit::FailedDrain);
            assert_eq!(exit_mode(mac, true, true, 1), Exit::Stop);
        }
    }

    #[test]
    fn only_a_recent_same_process_completed_drain_indicates_an_inherited_pid() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("drained.json");
        assert!(!inherited_pid(&file, 42));
        for body in [
            r#"{"pid":42,"unfinished_workers":1}"#,
            r#"{"pid":42}"#,
            "invalid",
        ] {
            workspace::write(&file, body.as_bytes()).unwrap();
            assert!(!inherited_pid(&file, 42));
        }
        workspace::write(&file, br#"{"pid":42,"unfinished_workers":0}"#).unwrap();
        assert!(inherited_pid(&file, 42));
        assert!(!inherited_pid(&file, 43));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(!inherited_pid(&link, 42));
        fs::File::open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(65))
            .unwrap();
        assert!(!inherited_pid(&file, 42));
    }
}
