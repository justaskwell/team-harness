//! Keep a scheduled command's process group pinned across worker failure.
//! Only the worker owns the other end of the unnamed socket. The group
//! leader receives EOF even on SIGKILL, independent of the daemon's lifetime.
use rustix::process::{self, Pid, Signal, kill_process_group};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{fs::MetadataExt, net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, ExitCode, Stdio},
    time::Duration,
};
use wait_timeout::ChildExt;

const STARTUP: Duration = Duration::from_secs(2);

pub fn watch() -> ExitCode {
    let _ = supervise();
    ExitCode::from(125)
}

fn supervise() -> io::Result<()> {
    let group = process::getpgrp();
    let parent = process::getppid().ok_or(io::ErrorKind::PermissionDenied)?;
    // A terminal, pipeline or unrelated process group must never qualify.
    if group.as_raw_pid() <= 1
        || group != process::getpid()
        || process::getpgid(Some(parent))? == group
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // The inherited task lease is a private regular file, never a terminal.
    let lease = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let metadata = lease.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.mode() & 0o077 != 0
        || metadata.uid() != process::geteuid().as_raw()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut channel = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    if !channel.peer_addr()?.is_unnamed() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    channel.set_read_timeout(Some(STARTUP))?;
    let mut header = [0; 8];
    channel.read_exact(&mut header)?;
    if header[..4] != parent.as_raw_pid().to_ne_bytes()
        || header[4..] != group.as_raw_pid().to_ne_bytes()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    channel.set_read_timeout(None)?;
    channel.write_all(&[1])?;
    // No other process inherits the worker's socket. An interrupted read
    // is retried by read_exact. EOF is the loss of this particular worker.
    let _ = channel.read_exact(&mut [0]);
    kill_process_group(group, Signal::KILL)?;
    Ok(())
}

pub(super) struct Guard {
    child: Child,
    channel: UnixStream,
}

impl Guard {
    pub(super) fn start(lease: &File) -> io::Result<Self> {
        let (owner, peer) = UnixStream::pair()?;
        owner.set_read_timeout(Some(STARTUP))?;
        let child = Command::new(env::current_exe()?)
            .arg("__schedule-watch")
            .process_group(0)
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(peer)))
            // The guard never writes stdout. A duplicate of the worker's
            // lock holds this execution lease through group termination.
            .stdout(Stdio::from(lease.try_clone()?))
            .stderr(Stdio::null())
            .spawn()?;
        let mut guard = Self {
            child,
            channel: owner,
        };
        guard.channel.write_all(&std::process::id().to_ne_bytes())?;
        guard.channel.write_all(&guard.child.id().to_ne_bytes())?;
        let mut ready = [0];
        guard.channel.read_exact(&mut ready)?;
        if ready != [1] {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(guard)
    }

    pub(super) fn group(&self) -> Pid {
        Pid::from_raw(self.child.id().cast_signed()).expect("watch process ID")
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // We have not waited for this child yet. Its PID stays reserved
        // until wait, even if the group leader itself was interrupted.
        let _ = kill_process_group(self.group(), Signal::KILL);
        // A just-forking descendant can miss the first signal. Retry
        // before reaping the group leader, never on a stored number.
        std::thread::sleep(Duration::from_millis(5));
        let _ = kill_process_group(self.group(), Signal::KILL);
        let _ = self.child.wait_timeout(Duration::from_secs(1));
    }
}
