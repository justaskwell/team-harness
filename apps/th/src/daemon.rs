//! One supervised process per OS user. Only durable records can authorize work.
mod manager;
mod service;

use crate::{Error, Result, cli, workspace};
use manager::{Manager, State};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::{SocketAddr, UnixStream},
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub use service::serve;

pub(crate) fn private_dir(name: &str, create: bool) -> Result<PathBuf> {
    let root = workspace::home()?.join(".th");
    workspace::directory(&root, create)?;
    let path = root.join(name);
    workspace::directory(&path, create)?;
    if path.try_exists()? && path.symlink_metadata()?.mode() & 0o077 != 0 {
        return Err(unsafe_path());
    }
    Ok(path)
}
fn dir(create: bool) -> Result<PathBuf> {
    private_dir("daemon", create)
}
fn unsafe_path() -> Error {
    Error::new(
        4,
        "UNSAFE_STATE",
        "Expected a private directory or an owned file. Check local state and permissions.",
    )
}
pub(crate) fn private_file(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta)
            if meta.is_file()
                && meta.uid() == rustix::process::geteuid().as_raw()
                && meta.nlink() == 1
                && meta.mode() & 0o022 == 0 =>
        {
            Ok(true)
        }
        Ok(_) => Err(unsafe_path()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
pub(crate) fn guard(path: &Path) -> Result<File> {
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        match workspace::lock(path) {
            Err(e) if e.code == "BUSY" && Instant::now() < end => {
                thread::sleep(Duration::from_millis(15));
            }
            r => return r,
        }
    }
}
fn socket_path() -> Result<PathBuf> {
    let socket = dir(false)?.join("control.sock");
    // Use the listener's native byte limit. An alternate socket directory
    // would break the private HOME boundary and could reach another service.
    SocketAddr::from_pathname(&socket).map_err(|_| {
        Error::new(
            4,
            "DAEMON_SOCKET_PATH_TOO_LONG",
            "The control socket path exceeds the OS limit. Check HOME. Use a shorter private HOME for a new test environment. Preserve existing data and approvals.",
        )
    })?;
    if let Ok(m) = socket.symlink_metadata()
        && (!m.file_type().is_socket()
            || m.uid() != rustix::process::geteuid().as_raw()
            || m.mode() & 0o077 != 0)
    {
        return Err(unsafe_path());
    }
    Ok(socket)
}

const QUERY_BUDGET: Duration = Duration::from_millis(900);

fn remaining(until: Instant) -> std::io::Result<Duration> {
    until
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| std::io::ErrorKind::TimedOut.into())
}

// A full Unix socket backlog can block connect before the I/O timeouts apply.
fn connect(path: &Path, until: Instant) -> std::io::Result<UnixStream> {
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        net::{self, AddressFamily, SocketAddrUnix, SocketType},
    };
    let fd = net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    let socket = UnixStream::from(fd);
    socket.set_nonblocking(true)?;
    if let Err(err) = net::connect(&socket, &SocketAddrUnix::new(path)?) {
        if err != rustix::io::Errno::INPROGRESS {
            return Err(err.into());
        }
        let timeout = Timespec::try_from(remaining(until)?.min(Duration::from_millis(300)))
            .expect("bounded connect timeout");
        if poll(&mut [PollFd::new(&socket, PollFlags::OUT)], Some(&timeout))? == 0 {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        if let Some(error) = socket.take_error()? {
            return Err(error);
        }
    }
    socket.set_nonblocking(false)?;
    Ok(socket)
}

fn request(line: &str, until: Instant) -> Result<Vec<u8>> {
    let mut sock = connect(&socket_path()?, until)?;
    let limit = Some(remaining(until)?);
    sock.set_read_timeout(limit)?;
    sock.set_write_timeout(limit)?;
    sock.write_all(line.as_bytes())?;
    sock.shutdown(Shutdown::Write)?;
    let mut bytes = Vec::new();
    sock.take(4 * 1024 * 1024).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn query(line: &str) -> Result<Value> {
    let bytes = request(line, Instant::now() + QUERY_BUDGET)?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn worker_parent() -> Result<rustix::process::Pid> {
    let denied = || {
        Error::new(
            3,
            "DAEMON_REQUIRED",
            "Only the active service can admit this worker.",
        )
    };
    let parent = rustix::process::getppid().ok_or_else(denied)?;
    // The daemon can close a slow control connection before receiving EOF.
    // Repeat only this read-only check, never a notification or host submission.
    let until = Instant::now() + QUERY_BUDGET;
    let mut reply = request("status", until)?;
    if reply.is_empty() && Instant::now() < until {
        reply = request("status", until)?;
    }
    if reply.is_empty() || Instant::now() >= until || rustix::process::getppid() != Some(parent) {
        return Err(denied());
    }
    let status: Value = serde_json::from_slice(&reply)?;
    if status["protocol"] != 1 || status["pid"] != parent.as_raw_pid() {
        return Err(denied());
    }
    Ok(parent)
}
pub(crate) fn notify_agent(id: &str) -> bool {
    query(&format!("agent {id}")).is_ok_and(|v| v["listener_ready"] == true)
}
pub(crate) fn listening() -> bool {
    query("status").is_ok_and(|v| v["listener_ready"] == true)
}
fn inspect(manager: &Manager, refresh: bool) -> Value {
    let mut report = json!({"scope":"user","backend":manager.backend,"installed_version":cli::VERSION,
        "service_state":"unknown","autostart_enabled":null,"daemon_ready":false,
        "running_version":null,"pid":null,"scheduler_ready":false,"listener_ready":false,
        "active_workers":0,"tasks":[],"routes":[],"blockers":[],"next_action":null,"gap":null});
    let state = match manager.observe() {
        Err(e) => {
            report["blockers"] = json!([e.code]);
            report["next_action"] =
                json!("Check the user manager and service definition. Run th daemon status.");
            return report;
        }
        Ok(s) => s,
    };
    report["autostart_enabled"] = json!(state.enabled);
    report["pid"] = json!(state.pid);
    report["service_state"] = json!(if state.pid.is_some() {
        "running"
    } else if state.failed {
        "failed"
    } else if state.loaded {
        "starting"
    } else {
        "stopped"
    });
    if let Err(e) = socket_path() {
        report["blockers"] = json!([e.code]);
        report["next_action"] = json!(e.message);
        return report;
    }
    if let Some(pid) = state.pid {
        if let Ok(data) = query(if refresh { "reload" } else { "status" })
            && data["pid"] == pid
            && data["protocol"] == 1
        {
            for key in [
                "running_version",
                "scheduler_ready",
                "listener_ready",
                "active_workers",
                "tasks",
                "routes",
                "gap",
                "blockers",
            ] {
                if !data[key].is_null() {
                    report[key] = data[key].clone();
                }
            }
            report["daemon_ready"] =
                json!(report["scheduler_ready"] == true && report["listener_ready"] == true);
        }
        if report["blockers"]
            .as_array()
            .is_some_and(|b| b.iter().any(|v| v == "DAEMON_UPDATING"))
        {
            report["next_action"] =
                json!("Let scheduled work finish and check th daemon status again.");
        } else if report["blockers"]
            .as_array()
            .is_some_and(|b| b.iter().any(|v| v == "AGENT_UPGRADE_BLOCKED"))
        {
            report["next_action"] = json!(
                "Preserve the private agents directory and backups. Check its format, permissions and writers. Run th daemon restart when idle after resolving the blocker."
            );
        } else if report["daemon_ready"] != true {
            report["blockers"]
                .as_array_mut()
                .unwrap()
                .push(json!("DAEMON_NOT_READY"));
            report["next_action"] = json!("th daemon restart");
        }
    } else {
        report["next_action"] = json!("th daemon start");
        if state.failed {
            report["blockers"] = json!(["DAEMON_FAILED"]);
        }
    }
    report
}

fn snapshot(refresh: bool) -> Value {
    Manager::new(Duration::from_secs(2)).map_or_else(|e|json!({"service_state":"unknown","daemon_ready":false,"autostart_enabled":null,"tasks":[],"blockers":[e.code]}),|m|inspect(&m,refresh))
}
pub fn schedule_snapshot() -> Value {
    snapshot(false)
}
pub fn schedule_state(id: &str, task: &str, refresh: bool) -> Value {
    let state = snapshot(refresh);
    let row = state["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["local_id"] == id && r["task"] == task)
        .unwrap_or(&Value::Null);
    json!({"service_state":state["service_state"],"scheduler_ready":state["scheduler_ready"],"autostart_enabled":state["autostart_enabled"],"daemon_ready":state["daemon_ready"],
        "loaded_revision":row["loaded_revision"],"next_run_at":row["next_run_at"]})
}
fn starts_service(op: &str) -> bool {
    matches!(op, "daemon.start" | "daemon.enable" | "daemon.restart")
}

pub fn available(op: &str) -> Result<()> {
    Manager::new(Duration::from_secs(2))?.observe()?;
    if starts_service(op) {
        socket_path()?;
    }
    Ok(())
}

fn change(m: &Manager, op: &str, prior: &State) -> Result<()> {
    let disable = op == "daemon.disable";
    if matches!(op, "daemon.stop" | "daemon.disable" | "daemon.restart") {
        m.stop(prior, disable)?;
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            let state = m.observe()?;
            if !state.loaded
                && state.pid.is_none()
                && query("status").is_err()
                && workspace::lock(&dir(true)?.join("owner.lock")).is_ok()
            {
                break;
            }
            if Instant::now() >= until {
                return Err(Error::new(
                    6,
                    "DAEMON_STOP_PENDING",
                    "Recheck th daemon status before continuing.",
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    if starts_service(op) {
        m.start(&m.observe()?, op == "daemon.enable")?;
    }
    Ok(())
}
pub fn control(op: &str) -> Result<Value> {
    let m = Manager::new(Duration::from_secs(18))?;
    if op == "daemon.status" {
        return Ok(inspect(&m, false));
    }
    let starting = starts_service(op);
    if starting {
        // Reject an impossible bind before installing a service or stopping
        // the previous instance. Stop and disable must remain available.
        socket_path()?;
    }
    let _lock = guard(&dir(true)?.join("control.lock"))?;
    let prior = m.observe()?;
    let enabled = match op {
        "daemon.enable" => true,
        "daemon.disable" => false,
        _ => prior.enabled,
    };
    let before = if prior.pid.is_some() {
        query("status").ok()
    } else {
        None
    };
    let outcome = change(&m, op, &prior);
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let mut observed = inspect(&m, false);
        observed["workers_before"] =
            json!(before.as_ref().and_then(|v| v["active_workers"].as_u64()));
        if let Err(e) = &outcome {
            return Err(Error::new(6, &e.code, &e.message).data(observed));
        }
        let reached = if starting {
            observed["daemon_ready"] == true
        } else {
            observed["service_state"] == "stopped"
        };
        if reached && observed["autostart_enabled"] == enabled {
            if !starting {
                thread::sleep(Duration::from_millis(120));
                let final_state = m.observe()?;
                if final_state.loaded || final_state.pid.is_some() || final_state.enabled != enabled
                {
                    continue;
                }
            }
            if let Some(old) = &before
                && matches!(op, "daemon.stop" | "daemon.disable" | "daemon.restart")
            {
                observed["unfinished_workers"] = service::drain_result(old);
            }
            return Ok(observed);
        }
        if Instant::now() >= end || observed["service_state"] == "unknown" {
            return Err(Error::new(
                6,
                "DAEMON_NOT_READY",
                "Could not verify the requested state. Check th daemon status.",
            )
            .data(observed));
        }
        thread::sleep(Duration::from_millis(100));
    }
}
