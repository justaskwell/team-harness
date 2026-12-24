//! Managed updates prepare a complete pair before any future invocation can activate it.
use crate::{Error, Result, cli::VERSION, runtime::output, workspace};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::{
    env,
    ffi::OsString,
    fs, io,
    os::unix::{fs::symlink, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
const INSTALLER: &str = include_str!("../../../skills/th/scripts/install.sh");
// Leave time after the installer's shared transfer budget to verify and stage.
const PREPARE_SECONDS: u64 = 330;
pub(crate) fn release_root() -> Option<PathBuf> {
    let root = workspace::home().ok()?.join(".th");
    let active = PathBuf::from("releases").join(VERSION);
    if root.is_symlink()
        || root.join("bin").is_symlink()
        || root.join("releases").is_symlink()
        || root.join(&active).is_symlink()
        || fs::read_link(root.join("bin/th")).ok()? != Path::new("../current/th")
        || root.canonicalize().ok()?.join(active).join("th")
            != env::current_exe().ok()?.canonicalize().ok()?
    {
        return None;
    }
    Some(root)
}
fn root() -> Option<PathBuf> {
    let root = release_root()?;
    (fs::read_link(root.join("current")).ok()? == PathBuf::from("releases").join(VERSION))
        .then_some(root)
}

// Service definitions follow the stable entry across a managed upgrade.
pub fn service_executable() -> io::Result<PathBuf> {
    if let Some(root) = release_root() {
        let bin = root.join("bin/th");
        if env::args_os().next().is_some_and(|arg| arg == bin) || managed() {
            return Ok(bin);
        }
    }
    env::current_exe()
}
pub fn managed() -> bool {
    root().is_some()
}
fn auto() -> bool {
    env::var_os("CI").is_none()
        && env::var_os("GITHUB_ACTIONS").is_none()
        && env::var_os("TH_AUTO_UPDATE").is_none_or(|s| s != "0")
}
pub(crate) fn parts(s: &str) -> Option<[u32; 3]> {
    let mut fields = s.split('.');
    let mut result = [0; 3];
    for item in &mut result {
        let n = fields.next()?;
        *item = n.parse().ok()?;
        if n != item.to_string() {
            return None;
        }
    }
    fields.next().is_none().then_some(result)
}
fn valid(path: &Path) -> io::Result<String> {
    let name = verify_release(path)?;
    if parts(&name) <= parts(VERSION) {
        return Err(io::Error::other("Pending release must be newer"));
    }
    Ok(name)
}
pub(crate) fn verify_release(path: &Path) -> io::Result<String> {
    let invalid = || io::Error::other("Invalid pending release");
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(invalid)?;
    if parts(name).is_none()
        || path.is_symlink()
        || path.join("skills").is_symlink()
        || path.join("skills/th").is_symlink()
    {
        return Err(invalid());
    }
    let mut expected = String::new();
    for file in ["th", "VERSION", "skills/th/SKILL.md"] {
        let f = path.join(file);
        if !f.symlink_metadata()?.is_file() {
            return Err(invalid());
        }
        let mut hash = Sha256::new();
        io::copy(&mut fs::File::open(f)?, &mut hash)?;
        writeln!(&mut expected, "{:x}  {file}", hash.finalize()).unwrap();
    }
    let manifest = path.join("manifest");
    if !manifest.symlink_metadata()?.is_file()
        || fs::read_to_string(manifest)? != expected
        || fs::read_to_string(path.join("VERSION"))?.trim() != name
    {
        return Err(invalid());
    }
    Ok(name.to_owned())
}
struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}
fn activate(root: &Path, args: Option<&[OsString]>) -> io::Result<String> {
    let temp = root.join(".install-lock");
    fs::create_dir(&temp)?;
    let lock = Lock(temp.clone());
    let pending = root.join("pending");
    let target = fs::read_link(&pending)?;
    let current = root.join("current");
    let prior = fs::read_link(&current)?;
    if target.parent() != Some(Path::new("releases"))
        || prior != PathBuf::from("releases").join(VERSION)
    {
        return Err(io::Error::other("Release target changed"));
    }
    let version = valid(&root.join(&target))?;
    let client = root.join(&target).join("th");
    let check = output(
        Command::new(&client)
            .arg("--version")
            .env_clear()
            .env("TH_AUTO_UPDATE", "0")
            .stdin(Stdio::null()),
        5,
        128,
    )
    .map_err(|_| io::Error::other("Could not check the candidate version"))?;
    if !check.status.success() || check.stdout != format!("th {version}\n").as_bytes() {
        return Err(io::Error::other("Version check failed"));
    }
    fs::rename(&pending, &current)?;
    if let Some(args) = args {
        // Release the installation lock before exec. A failed exec cannot undo a later upgrade.
        drop(lock);
        let failure = Command::new(&client).args(&args[1..]).exec();
        if fs::create_dir(&temp).is_ok() {
            let _rollback = Lock(temp.clone());
            if fs::read_link(&current)? == target {
                let saved = temp.join("restore");
                symlink(&prior, &saved)?;
                fs::rename(saved, current)?;
            }
        }
        return Err(failure);
    }
    Ok(version)
}
fn prepare(root: &Path) -> Result<String> {
    let result = output(
        Command::new("/bin/sh")
            .args(["-c", INSTALLER, "th-installer", "--prepare"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", root.parent().unwrap())
            .current_dir(root)
            .stdin(Stdio::null()),
        PREPARE_SECONDS,
        128,
    )?;
    if result.status.code() == Some(28) {
        return Err(Error::new(
            1,
            "UPDATE_FAILED",
            "The release download timed out. Check the connection and retry th update.",
        )
        .data(json!({"stage":"download","reason":"timeout"})));
    }
    if !result.status.success() {
        return Err(Error::new(
            1,
            "UPDATE_FAILED",
            "Could not prepare a verified release. Check connectivity, release availability and installation ownership.",
        ));
    }
    let s = String::from_utf8_lossy(&result.stdout).trim().to_string();
    if parts(&s).is_none() {
        return Err(Error::new(
            1,
            "INVALID_RELEASE",
            "Malformed release version",
        ));
    }
    Ok(s)
}
fn due(root: &Path) -> bool {
    root.join("last-check")
        .metadata()
        .and_then(|m| m.modified())
        .map_or(true, |stamp| {
            stamp
                .elapsed()
                .is_ok_and(|v| v >= Duration::from_secs(3600))
        })
}
fn worker(root: &Path) {
    let Ok(_guard) = workspace::lock(&root.join("update.lock")) else {
        return;
    };
    if !due(root) || workspace::write(&root.join("last-check"), b"").is_err() {
        return;
    }
    if let Err(error) = prepare(root) {
        let message = if error.data["reason"] == "timeout" {
            "Release download timed out. Run th update to retry.\n"
        } else {
            "Preparation failed. Run th update to retry.\n"
        };
        let _ = workspace::write(&root.join("update.log"), message.as_bytes());
    }
}
fn activate_pending(root: &Path, args: &[OsString]) {
    if root.join("pending").is_symlink() && activate(root, Some(args)).is_err() {
        let _ = workspace::write(
            &root.join("update.log"),
            b"Activation failed. Kept the running client.\n",
        );
    }
}

/// Keep update work off the dispatch path. Only a verified, activated
/// installation can replace the running service, never a prepared archive.
pub fn handoff(root: &Path) -> Option<PathBuf> {
    if managed() && auto() {
        if root.join("pending").is_symlink() {
            if activate(root, None).is_err() {
                let _ = workspace::write(
                    &root.join("update.log"),
                    b"Daemon activation failed. Use th update.\n",
                );
                return None;
            }
        } else {
            schedule("daemon");
        }
    }
    let path = fs::read_link(root.join("current")).ok()?;
    if path.parent() != Some(Path::new("releases")) || path.file_name()? == VERSION {
        return None;
    }
    verify_release(&root.join(path)).ok()?;
    Some(root.join("bin/th"))
}

pub fn startup(args: &[OsString]) -> bool {
    let mut words = args.iter().skip(1);
    while let Some(word) = words.next() {
        match word.to_str() {
            Some("--workspace") => {
                words.next();
            }
            Some("--non-interactive" | "--json") => {}
            Some(flag) if flag.starts_with("--workspace=") => {}
            Some("agent" | "daemon" | "schema") => return false,
            _ => break,
        }
    }
    if !auto() {
        return false;
    }
    if args.len() == 2 && args[1] == "__prepare-update" {
        if let Some(root) = root() {
            worker(&root);
        }
        return true;
    }
    if let Some(root) = root()
        && root.join("pending").is_symlink()
        && !crate::cli::cli().try_get_matches_from(args).is_ok_and(|m| {
            let (op, args) = crate::cli::leaf(&m);
            matches!(op.as_str(), "update" | "schedule.logs")
                || op == "doctor" && args.contains_id("skill")
        })
    {
        activate_pending(&root, args);
    }
    false
}
pub fn schedule(op: &str) {
    if !auto()
        || op.starts_with("schedule.")
        || op.starts_with("agent.")
        || op.starts_with("daemon.")
        || op == "cleanup"
        || matches!(
            op,
            "schema"
                | "update"
                | "doctor"
                | "workspace.list"
                | "workspace.forget"
                | "workspace.fill"
                | "operator.seed"
                | "status"
                | "init"
                | "diff"
                | "skill.list"
                | "skill.show"
                | "skill.search"
                | "skill.install"
                | "skill.uninstall"
                | "repo.list"
                | "repo.show"
                | "repo.search"
                | "repo.status"
        )
    {
        return;
    }
    if let Some(root) = root()
        && due(&root)
        && let Ok(mut child) = Command::new(root.join("current/th"))
            .env_clear()
            .env("HOME", root.parent().unwrap())
            .arg("__prepare-update")
            .current_dir(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}
pub fn manual() -> Result<Value> {
    let root = root().ok_or_else(|| {
        Error::new(
            1,
            "UNMANAGED_INSTALL",
            "Update using your original installer or rebuild this checkout",
        )
    })?;
    let _guard = workspace::lock(&root.join("update.lock"))?;
    let available = prepare(&root)?;
    let active = if available == VERSION {
        available.clone()
    } else {
        activate(&root, None).map_err(|_| {
            Error::new(
                1,
                "ACTIVATION_FAILED",
                "Check pending version and lock state",
            )
        })?
    };
    let guidance = crate::guidance::inspect(&active)?;
    let warnings = guidance.get("warning").into_iter().collect::<Vec<_>>();
    let ownership = &guidance["ownership"];
    Ok(
        json!({"previous_version":VERSION,"available_version":available,"active_version":active,"updated":active!=VERSION,
 "guidance":guidance,"warnings":warnings,"skill":ownership,"skill_updated":ownership=="managed"&&active!=VERSION,"pending":root.join("pending").is_symlink()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preparation_allows_for_download_and_verification() {
        let seconds: u64 = INSTALLER
            .lines()
            .find_map(|line| line.strip_prefix("download_budget="))
            .unwrap()
            .parse()
            .unwrap();
        assert!(PREPARE_SECONDS >= seconds + 30);
    }

    #[test]
    fn versions_are_ordered_numerically() {
        assert!(parts("1.10.2") > parts("1.9.13"));
        for s in ["1", "1.0.0-beta", "1.0.0/../", "v3.1.0", "2.00.3"] {
            assert!(parts(s).is_none());
        }
    }
}
