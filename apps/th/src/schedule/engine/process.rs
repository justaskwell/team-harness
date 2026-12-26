//! Supervise a single, bounded noninteractive process group. Never forward child streams.
use super::{super::guard::Guard, Task};
use crate::{Error, Result};
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use serde_json::{Value, json};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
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

#[derive(serde::Deserialize)]
struct Report {
    findings: u64,
    #[serde(default)]
    summary: Value,
    #[serde(skip)]
    progress: Progress,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Progress {
    coverage: Value,
    verification_required: Value,
}

// A child may accidentally send a header, URL or environment assignment.
// Discard the entire text rather than trying to edit secrets in place.
fn safe_summary(text: &str) -> bool {
    if text.len() > 512
        || text.trim().is_empty()
        || text.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    !super::inline_secret(text)
        && !lower
            .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
            .any(|word| {
                let key = word.trim_start_matches('-').replace('-', "_");
                super::secret_key(&key, true)
                    || matches!(
                        key.as_str(),
                        "basic" | "cookie" | "apikey" | "session" | "credential" | "credentials"
                    )
                    || key.ends_with("_session")
                    || [
                        "ghp_",
                        "gho_",
                        "github_pat_",
                        "sk_",
                        "xoxb_",
                        "xoxp_",
                        "akia",
                    ]
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
                    || word.starts_with("eyj") && text.contains('.')
            })
}

fn findings(mut pipe: ChildStdout, allow_details: bool) -> Receiver<Option<Report>> {
    let (send, recv) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut data = zeroize::Zeroizing::new(Vec::new());
        let prefix = pipe.by_ref().take(65536).read_to_end(&mut data);
        let excess = io::copy(&mut pipe, &mut io::sink());
        // Serde also accepts positional arrays for a derived struct. Only objects are reports.
        let report = if prefix.is_ok()
            && matches!(excess, Ok(0))
            && data.trim_ascii_start().starts_with(b"{")
        {
            if allow_details {
                // Keep the established count and summary even if new optional
                // fields are malformed or duplicated.
                serde_json::from_slice::<Report>(&data)
                    .ok()
                    .map(|mut report| {
                        report.progress = serde_json::from_slice(&data).unwrap_or_default();
                        report
                    })
            } else {
                // Skip arbitrary strings, even a valid summary. Only the
                // findings count may leave this reader.
                #[derive(serde::Deserialize)]
                struct Count {
                    findings: u64,
                }
                serde_json::from_slice::<Count>(&data)
                    .ok()
                    .map(|count| Report {
                        findings: count.findings,
                        summary: Value::Null,
                        progress: Progress::default(),
                    })
            }
        } else {
            None
        };
        let _ = send.send(report);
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

pub(in crate::schedule) struct Launch<'a> {
    pub lock: File,
    pub store: &'a super::super::Store<'a>,
    pub worker_lease: Option<&'a File>,
}

impl Launch<'_> {
    // Serialize the start with disable/forget, then let a nested th acquire its own lock.
    fn release(self, child: &mut Child, group: Pid) -> Result<()> {
        let mut channel = child.stdin.take().expect("launch gate");
        let signal = self
            .store
            .record_group(group.as_raw_pid().cast_unsigned())
            .and_then(|()| Ok(channel.write_all(&[1])?));
        drop(channel);
        if let Err(e) = signal {
            let _ = child.kill();
            let _ = child.wait_timeout(Duration::from_secs(2));
            return Err(e);
        }
        drop(self.lock);
        Ok(())
    }
}

pub(in crate::schedule) fn run(
    root: &Path,
    task: &Task,
    plan: &Value,
    stage: &Path,
    run_id: &str,
    guard: Option<Launch<'_>>,
    secrets: Option<crate::secrets::Table>,
) -> Result<Value> {
    let start = Instant::now();
    #[cfg(target_os = "linux")]
    let _ = rustix::process::set_child_subreaper(Some(Pid::INIT));
    let mut cmd = prepare(root, task, plan, stage, guard.is_some())?;
    let watcher = guard
        .as_ref()
        .and_then(|g| g.worker_lease)
        .map(Guard::start)
        .transpose()?;
    let scheduled = watcher.is_some();
    if let Some(watcher) = &watcher {
        cmd.process_group(watcher.group().as_raw_pid());
    }
    let allow_details = secrets.is_none();
    if let Some(table) = secrets {
        crate::secret_commands::inject(&mut cmd, &table)?;
    }
    let mut child = cmd.env("TH_RUN_ID", run_id).spawn().map_err(|_| {
        Error::new(
            1,
            "SCHEDULE_RUN_FAILED",
            "Could not launch the reviewed command",
        )
    })?;
    // Release the launcher's environment before supervising the command.
    drop(cmd);
    let group = watcher.as_ref().map_or_else(
        || Pid::from_raw(child.id().cast_signed()).expect("child PID"),
        Guard::group,
    );
    if let Some(gate) = guard {
        gate.release(&mut child, group)?;
    }
    let stream = findings(child.stdout.take().expect("piped stdout"), allow_details);
    let wait = child.wait_timeout(Duration::from_secs(task.timeout));
    let timed_out = matches!(wait, Ok(None));
    let mut status = wait.ok().flatten();
    // A program may return successfully while a descendant still holds the pipes.
    // Keep the deadline for cleanup independent of the task's run budget.
    let deadline = Instant::now() + Duration::from_secs(2);
    // The guard can safely signal its pinned group, even after the
    // reviewed command has exited. Never signal a recovered numeric PGID.
    drop(watcher);
    if status.is_none() || !gone(group) {
        if !scheduled {
            let _ = kill_process_group(group, Signal::KILL);
        }
        if status.is_none() {
            let _ = child.kill();
            status = child
                .wait_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()
                .flatten();
        }
        while !gone(group) && Instant::now() < deadline {
            // A descendant forking as the leader exits can miss the first
            // signal. Keep cleanup bounded by the original deadline.
            if !scheduled {
                let _ = kill_process_group(group, Signal::KILL);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    let reported = stream.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    let cleanup_incomplete = !gone(group) || status.is_none() || reported.is_err();
    let success = status.is_some_and(|s| s.success());
    let report = if success && !cleanup_incomplete && !timed_out {
        reported.ok().flatten()
    } else {
        None
    };
    let count = report.as_ref().map(|r| r.findings);
    let outcome = if timed_out {
        "timeout"
    } else if !success || cleanup_incomplete {
        "failed"
    } else if count.is_some_and(|n| n > 0) {
        "findings"
    } else {
        "success"
    };
    let mut result = json!({
        "outcome": outcome,
        "duration_ms": u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        "exit_code": status.and_then(|s| s.code()),
        "signal": status.and_then(|s| s.signal()),
        "findings": count,
        "cleanup_incomplete": cleanup_incomplete,
    });
    if let Some(report) = report {
        if let Value::String(text) = report.summary
            && safe_summary(&text)
        {
            result["summary"] = Value::String(text);
        }
        let progress = report.progress;
        if matches!(progress.coverage.as_str(), Some("complete" | "incomplete")) {
            result["coverage"] = progress.coverage;
        }
        if progress.verification_required.is_boolean() {
            result["verification_required"] = progress.verification_required;
        }
    }
    Ok(result)
}
