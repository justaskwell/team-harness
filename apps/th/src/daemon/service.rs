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
    process::{self, Command},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

struct Owner {
    scheduler: Dispatcher,
    messages: agent::Listener,
    stop: Arc<AtomicBool>,
    gap: Value,
    installation: Option<std::path::PathBuf>,
    update_check: Option<thread::JoinHandle<Option<std::path::PathBuf>>>,
}
impl Owner {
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
        if let Some(id) = line.strip_prefix("agent ") {
            if id == "registry" || th_mailbox::valid_id(id) {
                self.messages.notify();
                let ready = self.messages.status()["listener_ready"] == true;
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
        let listener = self.messages.status();
        let active = state["active_workers"].as_u64().unwrap_or_default()
            + listener["active_workers"].as_u64().unwrap_or_default();
        let mut blockers = state["blockers"].as_array().cloned().unwrap_or_default();
        blockers.extend(
            listener["blockers"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
        sock.write_all(&serde_json::to_vec(&json!({"protocol":1,"pid":process::id(),"running_version":cli::VERSION,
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
        self.messages.notify();
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            let remaining = self.scheduler.active()
                + self.messages.active()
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

fn confirm_manager() -> Result<()> {
    let m = Manager::new(Duration::from_secs(2))?;
    for _ in 0..10 {
        if m.observe()?.pid == Some(process::id()) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(Error::new(
        4,
        "NOT_SUPERVISED",
        "Use th daemon start to run the user service.",
    ))
}

pub fn serve() -> Result<()> {
    let home = dir(true)?;
    let _lease = workspace::lock(&home.join("owner.lock"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let requested = Arc::new(AtomicBool::new(false));
    for signum in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(signum, requested.clone())?;
        signal_hook::flag::register(signum, stop.clone())?;
    }
    confirm_manager()?;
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
        messages: agent::Listener::new(stop.clone())?,
        stop: stop.clone(),
        gap,
        // On macOS the executable path can follow a later change of the
        // current symlink. Pin the verified installation at service startup.
        installation: update::release_root(),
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
        if owner.scheduler.active() == 0
            && owner.messages.status()["active_workers"] == 0
            && let Some(bin) = owner.check_version(&mut next_check)
            && owner.messages.stop_if_idle(&stop)
        {
            new_client = Some(bin);
            break;
        }
        match sock.accept() {
            Ok((stream, _)) => {
                let _ = owner.respond(stream);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                use rustix::event::{PollFd, PollFlags, Timespec, poll};
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 500_000_000,
                };
                if let Err(err) = poll(&mut [PollFd::new(&sock, PollFlags::IN)], Some(&timeout))
                    && err != rustix::io::Errno::INTR
                {
                    return Err(std::io::Error::from(err).into());
                }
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
    workspace::write(
        &home.join("drained.json"),
        &serde_json::to_vec(&json!({"pid":process::id(),"unfinished_workers":remaining}))?,
    )?;
    workspace::write(&last, now().as_bytes())?;
    if let Some(bin) = new_client
        && !requested.load(Ordering::Acquire)
    {
        // exec retains the supervised PID. The close-on-exec lock is reacquired at startup.
        return Err(Command::new(bin).arg("__daemon").exec().into());
    }
    Ok(())
}
