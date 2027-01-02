//! Private terminal for one supervised Claude process. Terminal bytes are
//! never a source of authority, a conversation log or a delivery receipt.
use crate::{Error, Result};
use nix::{
    pty::{Winsize, openpty},
    sys::termios::{InputFlags, LocalFlags, tcgetattr},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{Errno, FdFlags, fcntl_setfd, read, write},
    process::{
        Pid, Signal, WaitId, WaitIdOptions as Flags, kill_process_group, test_kill_process_group,
        waitid,
    },
};
use std::{
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

fn unavailable() -> Error {
    Error::new(
        4,
        "JOB_TERMINAL_UNAVAILABLE",
        "Check the original interactive session.",
    )
}

fn uncertain() -> Error {
    Error::new(
        6,
        "JOB_TERMINAL_UNCERTAIN",
        "Check the original input and effects before continuing.",
    )
}

fn still_running() -> Error {
    Error::new(
        5,
        "JOB_STOP_UNVERIFIED",
        "Check the original worker and its process group.",
    )
}

pub(super) fn valid_prompt(text: &str) -> bool {
    let line = text.trim();
    text.len() <= 1200
        && !line.is_empty()
        && !line.starts_with(['/', '!'])
        // The interactive editor can interpret a trailing backslash as
        // line continuation. Reject controls, line separators and hidden
        // formatting too, without rewriting even one byte of a valid line.
        && !line.ends_with('\\')
        && text.chars().all(|c| matches!(c, '\'' | '"') || c.escape_debug().next() == Some(c))
}

pub(super) struct Terminal {
    child: Child,
    master: Option<OwnedFd>,
    reader: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    blocked: bool,
    last_interrupt: usize,
}

// Keep draining even during caller-side verification. Bound the read and
// check shutdown between chunks, including when the client floods stderr.
fn drain(fd: &OwnedFd, stop: &AtomicBool) {
    let mut buf = Zeroizing::new([0_u8; 8192]);
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    while !stop.load(Ordering::Acquire) {
        let mut watch = [PollFd::new(fd, PollFlags::IN)];
        match poll(&mut watch, Some(&timeout)) {
            Ok(0) | Err(Errno::INTR) => continue,
            Ok(_) if watch[0].revents().contains(PollFlags::IN) => (),
            _ => break,
        }
        match read(fd, &mut buf[..]) {
            Ok(1..) | Err(Errno::AGAIN | Errno::INTR) => (),
            _ => break,
        }
    }
}

impl Terminal {
    pub(super) fn start(command: &mut Command) -> Result<Self> {
        let size = Winsize {
            ws_row: 57,
            ws_col: 176,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&size), None).map_err(|_| unavailable())?;
        let (master, slave) = (pty.master, pty.slave);
        fcntl_setfd(&master, FdFlags::CLOEXEC).map_err(|_| unavailable())?;
        fcntl_setfd(&slave, FdFlags::CLOEXEC).map_err(|_| unavailable())?;
        let flags = fcntl_getfl(&master).map_err(|_| unavailable())?;
        fcntl_setfl(&master, flags | OFlags::NONBLOCK).map_err(|_| unavailable())?;
        let output = master.try_clone()?;
        let (stdin, stdout) = (slave.try_clone()?, slave.try_clone()?);
        // Prepare the drain before creating a potentially connected session.
        // Once spawn succeeds, the caller must get its handle even under
        // local resource pressure.
        let stop = Arc::new(AtomicBool::new(false));
        let reader_stop = Arc::clone(&stop);
        let reader = thread::Builder::new()
            .name("th-tty-drain".into())
            .spawn(move || drain(&output, &reader_stop))?;
        let child = command
            .process_group(0)
            .stdin(stdin)
            .stdout(stdout)
            .stderr(slave)
            .spawn();
        // Command retains configured stdio across spawns. Release all slave
        // handles here even on failure and even if the caller keeps Command.
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(child) = child else {
            stop.store(true, Ordering::Release);
            let _ = reader.join();
            return Err(unavailable());
        };
        Ok(Self {
            child,
            master: Some(master),
            reader: Some(reader),
            stop,
            blocked: false,
            last_interrupt: 0,
        })
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    fn group(&self) -> Pid {
        Pid::from_raw(self.pid().cast_signed()).expect("child process ID")
    }

    pub(super) fn alive(&mut self) -> Result<bool> {
        if self.master.is_none() {
            return Ok(false);
        }
        // Reserve the group leader's PID until close has finished signalling
        // its group. A saved PID must never be used for this purpose.
        waitid(
            WaitId::Pid(self.group()),
            Flags::EXITED | Flags::NOHANG | Flags::NOWAIT,
        )
        .map(|status| status.is_none())
        .map_err(|_| still_running())
    }

    fn ready(&mut self) -> Result<&OwnedFd> {
        if !self.alive()? || self.reader.as_ref().is_none_or(JoinHandle::is_finished) {
            return Err(unavailable());
        }
        let fd = self.master.as_ref().ok_or_else(unavailable)?;
        let mode = tcgetattr(fd).map_err(|_| unavailable())?;
        if mode
            .local_flags
            .intersects(LocalFlags::ECHO | LocalFlags::ICANON | LocalFlags::ISIG)
            || mode
                .input_flags
                .intersects(InputFlags::ICRNL | InputFlags::IGNCR | InputFlags::ISTRIP)
        {
            return Err(unavailable());
        }
        Ok(fd)
    }

    fn write_once(&mut self, bytes: &[u8]) -> Result<()> {
        if write(self.ready()?, bytes) == Ok(bytes.len()) {
            Ok(())
        } else {
            Err(uncertain())
        }
    }

    /// The caller must verify the exact native idle session and grant before
    /// entry and again before submission. Raw mode cannot identify a dialog.
    pub(super) fn send(&mut self, text: &str, verify: impl FnOnce() -> Result<()>) -> Result<()> {
        if !valid_prompt(text) {
            return Err(Error::input(
                "INVALID_JOB_INPUT",
                "Use one printable prompt of at most 1200 bytes.",
            ));
        }
        if self.blocked {
            return Err(uncertain());
        }
        // A partial write, a lost binding or an unknown submit leaves the
        // channel sealed. Never append a second draft or retry Return.
        self.blocked = true;
        self.write_once(text.as_bytes())?;
        thread::sleep(Duration::from_millis(300));
        verify()?;
        self.write_once(b"\r")?;
        self.blocked = false;
        Ok(())
    }

    /// A request only. The caller verifies an actual interruption and effects.
    pub(super) fn interrupt(&mut self, turn: usize) -> Result<()> {
        // A later turn can originate on another authorized device. Only
        // the caller's verified turn number can distinguish that case.
        if self.blocked || turn <= self.last_interrupt {
            return Err(uncertain());
        }
        self.blocked = true;
        self.write_once(b"\x1b")?;
        self.last_interrupt = turn;
        self.blocked = false;
        Ok(())
    }

    fn wait_for_exit(&mut self, millis: u64) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(millis);
        while Instant::now() < deadline && self.alive()? {
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn release(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        self.master.take();
    }

    pub(super) fn close(&mut self) -> Result<()> {
        let group = self.group();
        if self.master.is_some() {
            if !self.blocked {
                self.blocked = true;
                for millis in [350, 650] {
                    if self.write_once(b"\x03").is_err() {
                        break;
                    }
                    self.wait_for_exit(millis)?;
                }
            }
            if self.alive()? {
                let _ = kill_process_group(group, Signal::TERM);
                self.wait_for_exit(500)?;
            }
            // Also cover remaining group members after a graceful exit.
            // No signal may be sent once try_wait has released the leader.
            let _ = kill_process_group(group, Signal::KILL);
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if self.master.is_some() && self.child.try_wait()?.is_some() {
                self.release();
            }
            if self.master.is_none() && test_kill_process_group(group) == Err(Errno::SRCH) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(still_running())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if self.master.is_some() {
            let _ = self.close();
            self.release();
        }
    }
}
