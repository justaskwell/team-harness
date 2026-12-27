//! Distinct one-use handshakes for observing a receipt and pressing Send. The Swift helper stays in the
//! worker's process group, so daemon shutdown also reaps it on a worker crash.
use super::problem;
use crate::Result;
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Send,
    Observe,
}

pub(super) fn send(cmd: Command, grant: &mut dyn FnMut() -> Result<()>) -> Result<Output> {
    run(cmd, Action::Send, grant)
}

pub(super) fn observe(cmd: Command, mut admit: impl FnMut() -> Result<()>) -> Result<Output> {
    run(cmd, Action::Observe, &mut admit)
}

const DEADLINE: Duration = Duration::from_secs(16);

// A cold Swift interpreter may consume nearly the entire original deadline.
// Leave the send deadline untouched. Only a submitted observation can reserve
// a short AX read after startup, bounded by 24 seconds end to end.
fn after_ready(action: Action, remaining: Duration) -> Duration {
    match action {
        Action::Send => remaining,
        Action::Observe => remaining.max(Duration::from_secs(8)),
    }
}

fn run(mut cmd: Command, action: Action, grant: &mut dyn FnMut() -> Result<()>) -> Result<Output> {
    let start = Instant::now();
    let failed = || problem("adapter");
    let timeout = |step| match action {
        Action::Send => failed(),
        Action::Observe => super::read_timeout(step),
    };
    let (ready, ack): (&[u8], &[u8]) = match action {
        Action::Send => (b"ready\n", b"press\n"),
        Action::Observe => (b"observe\n", b"inspect\n"),
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failed())?;
    let stream = child.stdout.take().expect("piped");
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream.take(257));
        // Only a complete, exact first frame can request permission. Consume
        // the final response to EOF, never interpreting another grant request.
        let mut buf = Vec::new();
        if reader.read_until(b'\n', &mut buf).is_err() {
            return;
        }
        if buf == ready {
            if tx.send(None).is_err() {
                return;
            }
            buf.clear();
        }
        if reader.read_to_end(&mut buf).is_ok() && reader.into_inner().limit() > 0 {
            let _ = tx.send(Some(buf));
        }
    });
    let receipt = |until: Instant, step| {
        rx.recv_timeout(until.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => timeout(step),
                mpsc::RecvTimeoutError::Disconnected => failed(),
            })
    };
    let result = (|| {
        let mut until = start + DEADLINE;
        let stdout = if let Some(early) = receipt(until, "swift_start")? {
            // A read that did not acquire the window lock cannot attest state.
            if action == Action::Observe {
                return Err(failed());
            }
            early
        } else {
            let now = Instant::now();
            if now >= until {
                return Err(timeout("swift_start"));
            }
            until = now + after_ready(action, until - now);
            grant()?;
            if Instant::now() >= until {
                return Err(timeout("window_read"));
            }
            child
                .stdin
                .take()
                .expect("piped")
                .write_all(ack)
                .map_err(|_| failed())?;
            receipt(until, "window_read")?.ok_or_else(failed)?
        };
        let status = child
            .wait_timeout(until.saturating_duration_since(Instant::now()))
            .map_err(|_| failed())?
            .ok_or_else(|| timeout("window_read"))?;
        Ok(Output {
            status,
            stdout,
            stderr: Vec::new(),
        })
    })();
    if result.is_err() {
        // EOF denies a pending click and lets the adapter release its own
        // unchanged draft. Never leave it alive after the window lock drops.
        drop(child.stdin.take());
        if !matches!(child.wait_timeout(Duration::from_secs(2)), Ok(Some(_))) {
            let _ = child.kill();
            if !matches!(child.wait_timeout(Duration::from_secs(1)), Ok(Some(_))) {
                return Err(
                    problem("uncertain").data(serde_json::json!({"shutdown_uncertain":true}))
                );
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.env_clear().arg("-c").arg(script);
        cmd
    }

    #[test]
    fn startup_reserve_is_only_for_reading_an_existing_submission() {
        for left in [0, 1, 7, 8, 9, 16] {
            let remaining = Duration::from_secs(left);
            assert_eq!(after_ready(Action::Send, remaining), remaining);
            assert_eq!(
                after_ready(Action::Observe, remaining),
                Duration::from_secs(left.max(8))
            );
        }
    }

    #[test]
    fn observe_never_accepts_a_send_handshake_or_unlocked_state() {
        for script in ["echo ready", "echo completed", "printf observe", "exit 1"] {
            let e = observe(fake(script), || panic!("no admission")).unwrap_err();
            assert_eq!(e.code, "AGENT_HOST_UNSUPPORTED");
        }
        let mut count = 0;
        let result = observe(fake(
            "echo observe; read -r line && test \"$line\" = inspect || exit 1; read -r extra && exit 2; echo done"
        ), || {count += 1; Ok(())}).unwrap();
        assert_eq!(count, 1);
        assert!(result.status.success());
        assert_eq!(result.stdout, b"done\n");
    }

    #[test]
    fn a_busy_window_denies_the_observer_before_it_can_touch_ax() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = fake("echo observe; if read -r line; then : > touched; fi");
        cmd.current_dir(dir.path());
        let e = observe(cmd, || Err(problem("busy"))).unwrap_err();
        assert_eq!(e.code, "AGENT_HOST_PAUSED");
        assert!(!dir.path().join("touched").exists());
    }

    #[test]
    fn only_a_complete_request_can_receive_one_permit() {
        for (script, receipt) in [("echo draft", "draft\n"), ("printf ready", "ready")] {
            let out = send(fake(script), &mut || panic!("unexpected press")).unwrap();
            assert_eq!(out.stdout, receipt.as_bytes());
        }
        let mut count = 0;
        let out = send(
            fake(r#"echo ready; read -r x && test "$x" = press || exit 1; echo ready; read -r again && exit 1; echo done"#),
            &mut || { count += 1; Ok(()) },
        ).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"ready\ndone\n");
        assert_eq!(count, 1);
    }

    #[test]
    fn withdrawing_during_preparation_closes_the_pipe_without_clicking() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = fake("echo ready; if read -r x; then touch clicked; else : > refused; fi");
        cmd.current_dir(dir.path()).env("PATH", "/bin:/usr/bin");
        let err = send(cmd, &mut || Err(problem("identity"))).unwrap_err();
        assert_eq!(err.code, "AGENT_ACCESS_REQUIRED");
        assert!(dir.path().join("refused").exists());
        assert!(!dir.path().join("clicked").exists());
    }
}
