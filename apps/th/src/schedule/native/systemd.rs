//! Install only in the calling user's configuration. Reject other unit files,
//! overrides or drop-ins for our generated name before any native mutation.
use super::{Error, Result, Timer, conflict, manager, unavailable};

pub const DIRECTORY: [&str; 3] = [".config", "systemd", "user"];
pub const SUFFIXES: [&str; 2] = ["service", "timer"];
pub fn backend() -> &'static str {
    "systemd"
}

fn call(args: &[&str]) -> Result<String> {
    let mut command = vec!["--user", "--no-ask-password", "--no-pager"];
    command.extend_from_slice(args);
    let result = manager("/usr/bin/systemctl", &command)?;
    if result.status.success()
        || (result.status.code() == Some(4)
            && args.first() == Some(&"show")
            && String::from_utf8_lossy(&result.stdout)
                .lines()
                .any(|line| line == "LoadState=not-found"))
    {
        String::from_utf8(result.stdout).map_err(|_| unavailable())
    } else {
        Err(unavailable())
    }
}

pub fn available() -> Result<()> {
    if let Some(custom) = std::env::var_os("XDG_CONFIG_HOME")
        && !custom.is_empty()
        && crate::workspace::home()?.join(".config") != std::path::Path::new(&custom)
    {
        return Err(conflict());
    }
    call(&["show", "--property=Version"]).map(drop)
}

fn info(timer: &Timer, suffix: &str) -> Result<Option<String>> {
    let name = format!("{}.{suffix}", timer.label);
    let state = call(&[
        "show",
        "--property=Id,LoadState,ActiveState,UnitFileState,FragmentPath,DropInPaths,NeedDaemonReload,Description",
        &name,
    ])?;
    let exists = check_unit(&state, &name, super::text(&timer.path(suffix))?)?;
    Ok(exists.then_some(state))
}

fn check_unit(state: &str, name: &str, fragment: &str) -> Result<bool> {
    let has = |value: &str| state.lines().any(|l| l == value);
    if !has(&format!("Id={name}")) || !has("DropInPaths=") {
        return Err(conflict());
    }
    if has("LoadState=not-found") && has("FragmentPath=") {
        if has("ActiveState=inactive") {
            return Ok(false);
        }
        // A nonzero worker exit can survive removal and daemon-reload.
        // Only the exact service ID without a fragment can be a stale result.
        if name.ends_with(".service") && has("ActiveState=failed") {
            return Ok(true);
        }
    } else if has(&format!("FragmentPath={fragment}")) {
        return Ok(true);
    }
    Err(conflict())
}

fn retire_service(timer: &Timer) -> Result<()> {
    let Some(state) = info(timer, "service")? else {
        return Ok(());
    };
    if state.lines().any(|l| l == "ActiveState=failed") {
        // Keep real failures visible until retirement. Never clear another
        // unit's result or stop an in-flight worker.
        let name = format!("{}.service", timer.label);
        call(&["reset-failed", &name])?;
        if info(timer, "service")?.is_some_and(|s| !s.lines().any(|l| l == "ActiveState=inactive"))
        {
            return Err(unavailable());
        }
    } else if !state.lines().any(|l| l == "ActiveState=inactive") {
        return Err(Error::new(
            4,
            "SCHEDULE_BUSY",
            "The user service is still running. Recheck after completion.",
        ));
    }
    Ok(())
}

pub(super) fn installed(timer: &Timer, revision: &str) -> Result<bool> {
    let expected = format!("Description=Team Harness {} {revision}", timer.label);
    for suffix in SUFFIXES {
        let Some(state) = info(timer, suffix)? else {
            return Ok(false);
        };
        let has = |value: &str| state.lines().any(|l| l == value);
        if !has(&expected)
            || !has("LoadState=loaded")
            || has("NeedDaemonReload=yes")
            || (suffix == "timer" && (!has("ActiveState=active") || !has("UnitFileState=enabled")))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn unload(timer: &Timer) -> Result<()> {
    info(timer, "service")?;
    let name = format!("{}.timer", timer.label);
    let fragment = timer.path("timer");
    let wants = timer.directory.join("timers.target.wants");
    let link = wants.join(&name);
    let check_link = || -> Result<bool> {
        if !wants.try_exists()? {
            return Ok(false);
        }
        if !wants.symlink_metadata()?.is_dir() {
            return Err(conflict());
        }
        match link.read_link() {
            Ok(dst) if dst == fragment || dst == std::path::Path::new("..").join(&name) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            _ => Err(conflict()),
        }
    };
    let linked = check_link()?;
    if info(timer, "timer")?.is_some() || linked && fragment.try_exists()? {
        if fragment.try_exists()? {
            call(&["disable", "--now", &name])?;
        } else {
            call(&["stop", &name])?;
        }
        if info(timer, "timer")?.is_some_and(|s| {
            s.lines()
                .any(|l| l == "ActiveState=active" || l == "UnitFileState=enabled")
        }) {
            return Err(unavailable());
        }
    }
    // systemctl cannot disable an already removed unit file. Retire only
    // the corresponding link, after re-reading its exact destination.
    if !fragment.try_exists()? && check_link()? {
        std::fs::remove_file(link)?;
    }
    retire_service(timer)
}

pub(super) fn load(timer: &Timer) -> Result<()> {
    reload()?;
    info(timer, "service")?.ok_or_else(unavailable)?;
    info(timer, "timer")?.ok_or_else(unavailable)?;
    call(&["enable", "--now", &format!("{}.timer", timer.label)]).map(drop)
}

pub(super) fn reload() -> Result<()> {
    call(&["daemon-reload"]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_missing_failed_service_can_be_reset() {
        let name = "fixture.service";
        let expected = "/test/fixture.service";
        let state = "Id=fixture.service\nDropInPaths=\nLoadState=not-found\nFragmentPath=\nActiveState=failed";
        assert!(check_unit(state, name, expected).unwrap());
        let missing = state.replace("failed", "inactive");
        assert!(!check_unit(&missing, name, expected).unwrap());
        for other in [
            state.replace("fixture.service", "other.service"),
            state.replace("DropInPaths=", "DropInPaths=/foreign"),
            state.replace("FragmentPath=", "FragmentPath=/foreign"),
            state.replace("failed", "active"),
            state.replace("not-found", "loaded"),
        ] {
            assert!(check_unit(&other, name, expected).is_err(), "{other}");
        }
    }
}
