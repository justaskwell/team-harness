//! Use the signed-in user's GUI domain only. The manager and on-disk
//! `LaunchAgent` must agree before claiming a successful installation.
use super::{Error, Result, Timer, conflict, manager, text, unavailable};
use std::{path::Path, process::Output};

pub const DIRECTORY: [&str; 2] = ["Library", "LaunchAgents"];
pub const SUFFIXES: [&str; 1] = ["plist"];
pub fn backend() -> &'static str {
    "launchd"
}

fn domain() -> String {
    format!("gui/{}", rustix::process::geteuid().as_raw())
}
fn call(args: &[&str]) -> Result<Output> {
    manager("/bin/launchctl", args)
}
fn require(args: &[&str]) -> Result<()> {
    if call(args)?.status.success() {
        Ok(())
    } else {
        Err(unavailable())
    }
}

pub fn available() -> Result<()> {
    require(&["print", &domain()])
}

fn read(timer: &Timer) -> Result<Option<String>> {
    let out = call(&["print", &format!("{}/{}", domain(), timer.label)])?;
    if !out.status.success() {
        if out.status.code() == Some(113)
            || String::from_utf8_lossy(&out.stderr).contains("Could not find service")
        {
            return Ok(None);
        }
        return Err(unavailable());
    }
    let info = String::from_utf8(out.stdout).map_err(|_| conflict())?;
    let source = info
        .lines()
        .find_map(|s| s.trim().strip_prefix("path = "))
        .ok_or_else(conflict)?;
    let expected = timer.path("plist");
    let actual = Path::new(source);
    let same_path = actual == expected
        || (actual.file_name() == expected.file_name()
            && actual.parent().is_some_and(|p| {
                p.canonicalize()
                    .is_ok_and(|dir| timer.directory.canonicalize().ok() == Some(dir))
            }));
    if !same_path || !info.lines().any(|line| line.trim() == "__schedule-worker") {
        return Err(conflict());
    }
    Ok(Some(info))
}

pub(super) fn installed(timer: &Timer, revision: &str) -> Result<bool> {
    Ok(read(timer)?.is_some_and(|text| text.lines().any(|line| line.trim() == revision)))
}

pub(super) fn unload(timer: &Timer) -> Result<()> {
    if let Some(info) = read(timer)? {
        if info.lines().any(|line| line.trim().starts_with("pid = ")) {
            return Err(Error::new(
                4,
                "SCHEDULE_BUSY",
                "The LaunchAgent is still running. Recheck after completion.",
            ));
        }
        require(&["bootout", &format!("{}/{}", domain(), timer.label)])?;
        if read(timer)?.is_some() {
            return Err(unavailable());
        }
    }
    Ok(())
}

pub(super) fn load(timer: &Timer) -> Result<()> {
    require(&["bootstrap", &domain(), text(&timer.path("plist"))?])
}
