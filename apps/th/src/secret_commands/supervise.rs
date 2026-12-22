//! JSON mode owns the child process group. Never capture program output.
use super::launch::{launch_error, search};
use crate::{Error, Result};
use nix::{
    errno::Errno,
    spawn::{PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawn},
    sys::{
        signal::{SigSet, Signal, killpg},
        wait::{WaitPidFlag, WaitStatus, waitpid},
    },
    unistd::{Pid, SysconfVar, sysconf},
};
use serde_json::{Value, json};
use signal_hook::{
    consts::{SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM},
    iterator::Signals,
};
use std::{
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{self, IsTerminal, Read},
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

// Some spawn implementations surface a failed exec as a child exit of 127.
// Catch known errors before spawn. A real exit of 127 remains a child result.
fn check_image(path: &OsStr) -> nix::Result<()> {
    use rustix::fs::{Access, Mode, OFlags, access, open};
    let meta =
        fs::metadata(path).map_err(|e| Errno::from_raw(e.raw_os_error().unwrap_or_default()))?;
    if !meta.is_file() || access(path, Access::EXEC_OK).is_err() {
        return Err(Errno::EACCES);
    }
    // Leave execute-only files and binary formats to the kernel. Ordinary
    // text files require an explicit interpreter or a shebang.
    let mut head = [0u8; 256];
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    if let Ok(fd) = open(path, flags, Mode::empty())
        && let Ok(n) = File::from(fd).read(&mut head)
        && !head[..n].starts_with(b"#!")
        && head[..n]
            .iter()
            .all(|c| !c.is_ascii_control() || c.is_ascii_whitespace())
    {
        return Err(Errno::ENOEXEC);
    }
    Ok(())
}

fn spawn(argv: &[CString], vars: &[CString]) -> Result<Pid> {
    let bytes = argv
        .iter()
        .chain(vars)
        .map(|v| v.as_bytes_with_nul().len())
        .sum::<usize>();
    if let Ok(Some(max)) = sysconf(SysconfVar::ARG_MAX)
        && usize::try_from(max).is_ok_and(|max| bytes > max)
    {
        return Err(launch_error(Errno::E2BIG));
    }
    let null = File::options().read(true).write(true).open("/dev/null")?;
    let mut actions = PosixSpawnFileActions::init().map_err(launch_error)?;
    // A background process group reading the controlling terminal would be
    // suspended by SIGTTIN. Explicit files and pipes remain available.
    let start = i32::from(!io::stdin().is_terminal());
    for fd in start..=2 {
        actions
            .add_dup2(null.as_raw_fd(), fd)
            .map_err(launch_error)?;
    }
    let mut attr = PosixSpawnAttr::init().map_err(launch_error)?;
    attr.set_pgroup(Pid::from_raw(0)).map_err(launch_error)?;
    let mut defaults = SigSet::empty();
    defaults.add(Signal::SIGPIPE);
    attr.set_sigdefault(&defaults).map_err(launch_error)?;
    attr.set_flags(PosixSpawnFlags::POSIX_SPAWN_SETPGROUP | PosixSpawnFlags::POSIX_SPAWN_SETSIGDEF)
        .map_err(launch_error)?;
    search(&argv[0], |file| {
        check_image(OsStr::from_bytes(file.to_bytes()))?;
        posix_spawn(file, &actions, &attr, argv, vars)
    })
}

fn cancel(pid: Pid, signal: Signal, mut report: Value) -> Error {
    // Keep the group leader unreaped until the last kill. Its PID therefore
    // cannot be recycled into an unrelated group during the grace period.
    let _ = killpg(pid, signal);
    thread::sleep(Duration::from_millis(250));
    let _ = killpg(pid, Signal::SIGKILL);
    let deadline = Instant::now() + Duration::from_secs(2);
    let group = Pid::from_raw(-pid.as_raw());
    let mut reaped = false;
    let mut complete = false;
    while Instant::now() < deadline {
        match waitpid(group, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) => {}
            Ok(status) => {
                reaped |= status.pid() == Some(pid);
                continue;
            }
            Err(Errno::ECHILD) if reaped && killpg(pid, None) == Err(Errno::ESRCH) => {
                complete = true;
                break;
            }
            Err(_) => {}
        }
        thread::sleep(Duration::from_millis(10));
    }
    report["stage"] = json!("interrupted");
    report["signal"] = json!(signal as i32);
    report["cleanup_incomplete"] = json!(!complete);
    Error::new(
        128 + u8::try_from(signal as i32).unwrap_or(1),
        "PROGRAM_INTERRUPTED",
        "Interrupted the program. Check for partial effects before retrying.",
    )
    .data(report)
}

pub(super) fn run(
    argv: &[CString],
    vars: Zeroizing<Vec<CString>>,
    mut report: Value,
) -> Result<Value> {
    let mut signals = Signals::new([SIGCHLD, SIGHUP, SIGINT, SIGTERM, SIGQUIT])?;
    #[cfg(target_os = "linux")]
    let _ = rustix::process::set_child_subreaper(Some(rustix::process::Pid::INIT));
    let pid = spawn(argv, &vars)?;
    drop(vars);
    report["started"] = json!(true);
    let (code, signal) = loop {
        match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::Exited(_, code)) => break (Some(code), None),
            Ok(WaitStatus::Signaled(_, sig, _)) => break (None, Some(sig as i32)),
            Err(Errno::EINTR) => continue,
            Err(_) => {
                return Err(Error::new(
                    1,
                    "PROGRAM_STATUS_UNKNOWN",
                    "Could not observe the program's exit. Check its effects before retrying.",
                )
                .data(json!({"started":true, "stage":"wait"})));
            }
            _ => {}
        }
        if let Some(sig) = signals.wait().find(|&sig| sig != SIGCHLD)
            && let Ok(signal) = Signal::try_from(sig)
        {
            return Err(cancel(pid, signal, report));
        }
    };
    report["stage"] = json!("finished");
    report["exit_code"] = json!(code);
    report["signal"] = json!(signal);
    if code == Some(0) {
        Ok(report)
    } else {
        Err(Error::new(
            1,
            "PROGRAM_FAILED",
            "The program failed. Check its effects before retrying.",
        )
        .data(report))
    }
}
