//! One private, one-use approval to press Send. The Swift helper stays in the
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

pub(super) fn send(mut cmd: Command, grant: &mut dyn FnMut() -> Result<()>) -> Result<Output> {
    let until = Instant::now() + Duration::from_secs(16);
    let remaining = || until.saturating_duration_since(Instant::now());
    let failed = || problem("adapter");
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
        if buf == b"ready\n" {
            if tx.send(None).is_err() {
                return;
            }
            buf.clear();
        }
        if reader.read_to_end(&mut buf).is_ok() && reader.into_inner().limit() > 0 {
            let _ = tx.send(Some(buf));
        }
    });
    let receipt = || rx.recv_timeout(remaining()).map_err(|_| failed());
    let result = (|| {
        let stdout = if let Some(early) = receipt()? {
            early
        } else {
            grant()?;
            if remaining().is_zero() {
                return Err(failed());
            }
            child
                .stdin
                .take()
                .expect("piped")
                .write_all(b"press\n")
                .map_err(|_| failed())?;
            receipt()?.ok_or_else(failed)?
        };
        let status = child
            .wait_timeout(remaining())
            .map_err(|_| failed())?
            .ok_or_else(failed)?;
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
