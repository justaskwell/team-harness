use super::{Report, expired, owned};
use crate::{Result, update, workspace};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

struct InstallLock(PathBuf);
impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(target_os = "macos")]
fn idle(path: &Path) -> bool {
    crate::runtime::output(
        std::process::Command::new("/usr/sbin/lsof")
            .args(["-nP", "-t"])
            .arg(path),
        3,
        8192,
    )
    .is_ok_and(|o| o.status.code() == Some(1) && o.stderr.is_empty() && o.stdout.is_empty())
}
#[cfg(not(target_os = "macos"))]
fn idle(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(file) = path.metadata() else {
        return false;
    };
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for item in entries {
        let Ok(p) = item else { return false };
        if p.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let dir = p.path();
        if dir
            .metadata()
            .is_ok_and(|m| m.uid() == rustix::process::geteuid().as_raw())
        {
            match dir.join("exe").metadata() {
                Ok(m) if m.dev() == file.dev() && m.ino() == file.ino() => return false,
                Err(e) if e.kind() != io::ErrorKind::NotFound => return false,
                _ => (),
            }
        }
    }
    true
}
fn exact(dir: &Path, names: &[&str]) -> bool {
    owned(dir, true)
        && fs::read_dir(dir).is_ok_and(|mut entries| {
            entries.all(|e| {
                e.is_ok_and(|f| f.file_name().to_str().is_some_and(|s| names.contains(&s)))
            })
        })
}
fn managed(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    exact(dir, &["th", "VERSION", "manifest", "skills"])
        && exact(&dir.join("skills"), &["th"])
        && exact(&dir.join("skills/th"), &["SKILL.md"])
        && ["th", "VERSION", "manifest", "skills/th/SKILL.md"]
            .iter()
            .all(|f| owned(&dir.join(f), false))
        && dir
            .join("th")
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o100 != 0)
        && update::verify_release(dir).is_ok()
}
fn remove_release(dir: &Path) -> io::Result<()> {
    for file in ["th", "VERSION", "manifest", "skills/th/SKILL.md"] {
        fs::remove_file(dir.join(file))?;
    }
    fs::remove_dir(dir.join("skills/th"))?;
    fs::remove_dir(dir.join("skills"))?;
    fs::remove_dir(dir)
}

fn releases(root: &Path, r: &mut Report) -> Result<()> {
    let dir = root.join("releases");
    if !owned(&dir, true) {
        return Ok(());
    }
    let Ok(current) = fs::read_link(root.join("current")) else {
        return Ok(());
    };
    if current.parent() != Some(Path::new("releases")) || !managed(&root.join(&current)) {
        r.protect(&dir, "unknown_installation");
        return Ok(());
    }
    let active = update::parts(current.file_name().unwrap().to_str().unwrap()).unwrap();
    let pending = match fs::read_link(root.join("pending")) {
        Ok(p) => Some(root.join(p)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => {
            r.protect(&dir, "unknown_pending");
            return Ok(());
        }
    };
    let mut versions = vec![];
    for item in fs::read_dir(&dir)? {
        let p = item?.path();
        let Some(v) = p
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(update::parts)
        else {
            continue;
        };
        if v >= active || Some(&p) == pending.as_ref() {
            r.protect(&p, "current_or_staged");
        } else if managed(&p) {
            versions.push((v, p));
        } else {
            r.protect(&p, "unverified_installation");
        }
    }
    versions.sort_unstable();
    if let Some((_, p)) = versions.pop() {
        r.protect(&p, "rollback");
    }
    for (_, p) in versions {
        if idle(&p.join("th")) {
            r.candidate(&p, "superseded_release", || remove_release(&p));
        } else {
            r.protect(&p, "in_use_or_unknown");
        }
    }
    Ok(())
}
fn downloads(root: &Path, r: &mut Report) -> Result<()> {
    for item in fs::read_dir(root)? {
        let file = item?;
        let p = file.path();
        if !file
            .file_name()
            .to_str()
            .and_then(|s| s.strip_prefix(".stage."))
            .is_some_and(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            || !owned(&p, true)
            || !expired(&p)
        {
            continue;
        }
        let mut files = vec![];
        for entry in fs::read_dir(&p)? {
            let f = entry?;
            let n = f.file_name();
            let name = n.to_string_lossy();
            let archive = [
                "-aarch64-apple-darwin.tar.gz",
                "-x86_64-unknown-linux-gnu.tar.gz",
            ]
            .iter()
            .any(|suffix| {
                name.strip_prefix("th-v")
                    .and_then(|s| s.strip_suffix(suffix))
                    .and_then(update::parts)
                    .is_some()
            });
            if !(archive
                || matches!(
                    name.as_ref(),
                    "latest" | "checksums" | "selected" | "names" | "types"
                ))
                || !owned(&f.path(), false)
                || !expired(&f.path())
            {
                files.clear();
                break;
            }
            files.push(f.path());
        }
        if files.is_empty() {
            r.protect(&p, "unrecognized_stage");
            continue;
        }
        r.candidate(&p, "abandoned_download", || {
            for f in files {
                fs::remove_file(f)?;
            }
            fs::remove_dir(&p)
        });
    }
    Ok(())
}

pub(super) fn collect(root: &Path, r: &mut Report) -> Result<()> {
    let install = root.join(".install-lock");
    let update = root.join("update.lock");
    let _update = if r.dry_run && !update.try_exists()? {
        None
    } else {
        Some(workspace::lock(&update)?)
    };
    let _install = if r.dry_run {
        if install.symlink_metadata().is_ok() {
            r.protect(root, "installer_busy");
            return Ok(());
        }
        None
    } else {
        if let Err(e) = fs::create_dir(&install) {
            if e.kind() == io::ErrorKind::AlreadyExists {
                r.protect(root, "installer_busy");
                return Ok(());
            }
            return Err(e.into());
        }
        Some(InstallLock(install))
    };
    let log = root.join("update.log");
    if owned(&log, false)
        && log.metadata()?.len() <= 256
        && fs::read_to_string(&log)?.starts_with("Preparation failed.")
    {
        r.old_file(&log, "expired_update_diagnostic");
    }
    downloads(root, r)?;
    releases(root, r)
}
