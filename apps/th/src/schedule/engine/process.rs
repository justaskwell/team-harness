//! Supervise a single, bounded noninteractive process group. Never forward child streams.
use super::Task;
use crate::{Error, Result};
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use serde_json::{Value, json};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::{Path, PathBuf},
    process::{ChildStdout, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

// This helper runs in the future child's process group. A closed pipe
// means the parent died before durably recording that group.
pub fn launch(args: &[std::ffi::OsString]) -> std::process::ExitCode {
    let mut go = [0];
    if args.is_empty() || io::stdin().read_exact(&mut go).is_err() || go != [1] {
        return std::process::ExitCode::from(125);
    }
    let _ = Command::new(&args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .exec();
    std::process::ExitCode::from(126)
}

fn prepare(root: &Path, task: &Task, plan: &Value, stage: &Path, gate: bool) -> Result<Command> {
    let skill = task.name.contains('/');
    let mut argv = task.run.iter().map(PathBuf::from).collect::<Vec<_>>();
    argv[0] = PathBuf::from(plan["program"].as_str().expect("verified program"));
    if let Some(index) = plan["entry"].as_u64() {
        let index = usize::from(index == 1);
        argv[index] = stage.join(&argv[index]);
    }
    let mut cmd = if gate {
        let mut c = Command::new(env::current_exe()?);
        c.arg("__schedule-exec").args(&argv);
        c
    } else {
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        c
    };
    cmd.current_dir(if skill { stage } else { root })
        .process_group(0)
        .env_clear()
        .env("PATH", plan["path"].as_str().expect("verified path"))
        .env("TH_WORKSPACE_ROOT", root)
        .env("TH_AUTO_UPDATE", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(if gate { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for name in ["HOME", "USER", "LANG", "LC_ALL", "TMPDIR", "TZ"] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    Ok(cmd)
}

fn findings(mut pipe: ChildStdout) -> Receiver<Option<u64>> {
    let (send, recv) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut data = Vec::new();
        let prefix = pipe.by_ref().take(65537).read_to_end(&mut data);
        let count = match prefix {
            Ok(n) if n <= 65536 => serde_json::from_slice::<Value>(&data)
                .ok()
                .and_then(|v| v["findings"].as_u64()),
            _ => None,
        };
        let _ = io::copy(&mut pipe, &mut io::sink());
        let _ = send.send(count);
    });
    recv
}

fn gone(group: Pid) -> bool {
    // On Linux subreaping keeps orphaned grandchildren waitable even when
    // the container's init does not reap them. Wait only in our own group,
    // after Child has collected the leader's exit status.
    #[cfg(target_os = "linux")]
    {
        use rustix::process::{WaitOptions, waitpgid};
        while matches!(waitpgid(group, WaitOptions::NOHANG), Ok(Some(_))) {}
    }
    test_kill_process_group(group) == Err(rustix::io::Errno::SRCH)
}

pub(super) fn run(
    root: &Path,
    task: &Task,
    plan: &Value,
    stage: &Path,
    guard: Option<(File, &super::super::Store<'_>)>,
) -> Result<Value> {
    let start = Instant::now();
    #[cfg(target_os = "linux")]
    let _ = rustix::process::set_child_subreaper(Some(Pid::INIT));
    let mut child = prepare(root, task, plan, stage, guard.is_some())?
        .spawn()
        .map_err(|_| {
            Error::new(
                1,
                "SCHEDULE_RUN_FAILED",
                "Could not launch the reviewed command",
            )
        })?;
    // Serialize the start with disable/forget, then let a nested th acquire its own lock.
    if let Some((lock, store)) = guard {
        let mut channel = child.stdin.take().expect("launch gate");
        let signal = store
            .record_group(child.id())
            .and_then(|()| Ok(channel.write_all(&[1])?));
        drop(channel);
        if let Err(e) = signal {
            let _ = child.kill();
            let _ = child.wait_timeout(Duration::from_secs(2));
            return Err(e);
        }
        drop(lock);
    }
    let group = Pid::from_raw(child.id().cast_signed()).expect("child PID");
    let stream = findings(child.stdout.take().expect("piped stdout"));
    let wait = child.wait_timeout(Duration::from_secs(task.timeout));
    let timed_out = matches!(wait, Ok(None));
    let mut status = wait.ok().flatten();
    // A program may return successfully while a descendant still holds the pipes.
    // Keep the deadline for cleanup independent of the task's run budget.
    let deadline = Instant::now() + Duration::from_secs(2);
    if status.is_none() || !gone(group) {
        let _ = kill_process_group(group, Signal::KILL);
        if status.is_none() {
            let _ = child.kill();
            status = child
                .wait_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()
                .flatten();
        }
        while !gone(group) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }
    let reported = stream.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    let cleanup_incomplete = !gone(group) || status.is_none() || reported.is_err();
    let success = status.is_some_and(|s| s.success());
    let count = if success {
        reported.ok().flatten()
    } else {
        None
    };
    let outcome = if timed_out {
        "timeout"
    } else if !success || cleanup_incomplete {
        "failed"
    } else if count.is_some_and(|n| n > 0) {
        "findings"
    } else {
        "success"
    };
    Ok(json!({
        "outcome": outcome,
        "duration_ms": u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        "exit_code": status.and_then(|s| s.code()),
        "signal": status.and_then(|s| s.signal()),
        "findings": count,
        "cleanup_incomplete": cleanup_incomplete,
    }))
}
