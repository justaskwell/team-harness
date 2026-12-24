//! Private state per checkout. Task approvals, execution claims and disposable
//! history have different lifetimes. Keep a claim through loss of the run log.
use super::{Task, access::Scope};
use crate::{Error, Result, workspace};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

pub fn digest(value: &impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}
fn unsafe_path() -> Error {
    Error::new(
        4,
        "UNSAFE_SCHEDULE_STATE",
        "Expected private, locally owned task records",
    )
}
fn owned(p: &Path, dir: bool) -> Result<bool> {
    match p.symlink_metadata() {
        Ok(m)
            if m.uid() == rustix::process::geteuid().as_raw()
                && m.mode() & 0o022 == 0
                && (if dir {
                    m.is_dir()
                } else {
                    m.is_file() && m.nlink() == 1
                }) =>
        {
            Ok(true)
        }
        Ok(_) => Err(unsafe_path()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn private(parts: &[&str], create: bool) -> Result<PathBuf> {
    let mut path = workspace::home()?;
    for part in parts {
        if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || matches!(*part, "." | "..")
        {
            return Err(unsafe_path());
        }
        path.push(part);
        if !owned(&path, true)? && create {
            if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&path)
                && e.kind() != ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
            if !owned(&path, true)? {
                return Err(unsafe_path());
            }
        }
    }
    Ok(path)
}
fn read<T: serde::de::DeserializeOwned>(p: &Path) -> Result<Option<T>> {
    if !owned(p, false)? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&fs::read(p)?)?))
}
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Grant {
    pub fingerprint: String,
    pub activated: String,
    pub cron: String,
    pub secrets: Option<Scope>,
}
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub name: String,
    pub revision: String,
    pub personal: Option<Task>,
    pub cron: Option<String>,
    pub timeout: Option<u64>,
    pub grant: Option<Grant>,
}
impl Settings {
    fn validate(&self, name: &str) -> Result<()> {
        if self.name != name
            || self.revision.is_empty()
            || self
                .personal
                .as_ref()
                .is_some_and(|t| t.name != name || name.contains('/'))
        {
            return Err(unsafe_path());
        }
        super::validate_name(name)
    }

    pub(super) fn retains_config(&self) -> bool {
        self.personal.is_some()
            || self.grant.is_some()
            || self.cron.is_some()
            || self.timeout.is_some()
    }
}

#[derive(Serialize, Deserialize, Default)]
pub struct Runs {
    pub active: Option<Value>,
    pub last: Option<Value>,
    pub manual: Option<Value>,
    pub occurrence: Option<String>,
}
pub struct Store<'a> {
    pub id: &'a str,
    pub name: &'a str,
}
impl Store<'_> {
    fn path(&self, extension: &str, create: bool) -> Result<PathBuf> {
        Ok(private(&[".th", "schedules", self.id], create)?
            .join(format!("{}.{extension}", digest(&self.name)?)))
    }
    pub fn settings(&self) -> Result<Settings> {
        let Some(settings) = read::<Settings>(&self.path("json", false)?)? else {
            return Ok(Settings {
                name: self.name.into(),
                ..Settings::default()
            });
        };
        settings.validate(self.name)?;
        Ok(settings)
    }
    pub fn save(&self, task: &Settings) -> Result<()> {
        workspace::write(&self.path("json", true)?, &serde_json::to_vec(task)?)
    }
    pub fn runs(&self) -> Result<Runs> {
        Ok(read(&self.path("runs", false)?)?.unwrap_or_default())
    }
    pub fn claim(&self) -> Result<File> {
        workspace::lock(&self.path("lock", true)?).map_err(|e| {
            if e.code == "BUSY" {
                Error::new(4, "SCHEDULE_BUSY", "This task is already running")
            } else {
                e
            }
        })
    }
    pub fn record_group(&self, group: u32) -> Result<()> {
        let mut claims = self.runs()?;
        let active = claims.active.as_mut().ok_or_else(unsafe_path)?;
        active["process_group"] = json!(group);
        if active["secrets"].is_object() {
            // The gate may open immediately after this write. Never infer a safe retry
            // from a missing completion record.
            active["secrets"]["delivery"] = json!("uncertain");
        }
        self.save_runs(&claims)
    }
    pub fn running(&self, record: &Value) -> Result<bool> {
        let file = self.path("lock", false)?;
        if owned(&file, false)? {
            match File::open(file)?.try_lock() {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => return Ok(true),
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        group_live(record)
    }
    pub fn save_runs(&self, runs: &Runs) -> Result<()> {
        workspace::write(&self.path("runs", true)?, &serde_json::to_vec(runs)?)
    }
    fn history(&self, create: bool) -> Result<PathBuf> {
        private(
            &[".th", "logs", "schedules", self.id, &digest(&self.name)?],
            create,
        )
    }
    pub fn log(&self, record: &Value) -> Result<()> {
        let dir = self.history(true)?;
        let path = dir.join(format!(
            "{}-{}.json",
            chrono::Utc::now().timestamp_micros(),
            uuid::Uuid::new_v4()
        ));
        workspace::write(&path, &serde_json::to_vec(record)?)?;
        // Only files with our exact timestamp and UUID naming convention.
        let names = log_files(&dir)?;
        for (i, old) in names.into_iter().enumerate() {
            if i >= 256 || crate::cleanup::expired(&old) {
                fs::remove_file(old)?;
            }
        }
        Ok(())
    }
    pub fn disable(&self, s: &mut Settings, remove: bool) -> Result<()> {
        // Revoke under the checkout lock before checking retirement of a live
        // process. A disabled task retains evidence of any already admitted run.
        if s.grant.take().is_some() || (!remove && s.revision.is_empty()) {
            s.revision = uuid::Uuid::new_v4().to_string();
            self.save(s)?;
        }
        if !remove {
            return Ok(());
        }
        let _guard = self.claim()?;
        if let Some(active) = self.runs()?.active
            && group_live(&active)?
        {
            return Err(Error::new(
                4,
                "SCHEDULE_BUSY",
                "The previous command group is still active",
            ));
        }
        s.revision = uuid::Uuid::new_v4().to_string();
        s.personal = None;
        s.timeout = None;
        s.cron = None;
        self.save(s)?;
        // The claim and process-group check exclude live commands.
        let mut records = self.runs()?;
        if let Some(mut run) = records.active.take() {
            run["outcome"] = json!("unknown");
            records.last = Some(run.clone());
            if run["trigger"] == "manual" {
                records.manual = Some(run.clone());
            }
            self.save_runs(&records)?;
            let _ = self.log(&run);
        }
        Ok(())
    }
}
fn group_live(record: &Value) -> Result<bool> {
    // Scheduled workers and their group leaders share the execution lease.
    // After it is released, a reused PGID cannot prove a live attempt.
    if record["trigger"] == "scheduled" {
        return Ok(false);
    }
    let Some(value) = record.get("process_group").filter(|p| !p.is_null()) else {
        return Ok(false);
    };
    let id = value
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 1)
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(unsafe_path)?;
    if rustix::process::test_kill_process_group(id) == Err(rustix::io::Errno::SRCH) {
        return Ok(false);
    }
    // Some minimal Linux init processes never reap an orphan. A zombie can
    // no longer run code. Refuse removal if any other group member remains.
    #[cfg(target_os = "linux")]
    {
        let mut zombie = false;
        for item in fs::read_dir("/proc")? {
            let entry = item?;
            if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
                continue;
            }
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            if let Some((_, tail)) = stat.rsplit_once(") ") {
                let mut parts = tail.split_whitespace();
                let state = parts.next();
                if parts.nth(1).and_then(|v| v.parse::<i32>().ok())
                    == Some(id.as_raw_nonzero().get())
                {
                    if state != Some("Z") {
                        return Ok(true);
                    }
                    zombie = true;
                }
            }
        }
        if zombie {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn log_files(dir: &Path) -> Result<Vec<PathBuf>> {
    if !owned(dir, true)? {
        return Ok(vec![]);
    }
    let mut files = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if let Some((time, id)) = item
            .file_name()
            .to_str()
            .and_then(|s| s.strip_suffix(".json"))
            .and_then(|s| s.split_once('-'))
            && time.parse::<i64>().is_ok()
            && uuid::Uuid::try_parse(id).is_ok()
            && owned(&path, false)?
        {
            files.push(path);
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files)
}

// A one-time or retired task can still have logs without any current settings.
pub fn logs(id: &str, task: Option<&str>, run: Option<&str>, failed: bool) -> Result<Vec<Value>> {
    let files = if let Some(name) = task {
        log_files(&Store { id, name }.history(false)?)?
    } else {
        let mut files = Vec::new();
        for dir in directories(&private(&[".th", "logs", "schedules", id], false)?)? {
            if dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                files.extend(log_files(&dir)?);
            }
        }
        files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        files
    };
    let mut rows = Vec::new();
    for path in files {
        if let Some(v) = read::<Value>(&path)?
            && v["local_id"] == id
            && let Some(name) = v["task"].as_str()
            && task.map_or_else(|| super::validate_name(name).is_ok(), |t| name == t)
            && run.is_none_or(|r| v["run_id"] == r)
            && (!failed || matches!(v["outcome"].as_str(), Some("failed" | "timeout")))
            && path.parent().and_then(Path::file_name) == Some(digest(&name)?.as_ref())
        {
            rows.push(v);
        }
    }
    Ok(rows)
}

/// Enumeration for the service isolates a broken record from adjacent
/// schedules. Commands that require a complete inventory still fail closed.
pub(super) fn scan(id: &str) -> Result<Vec<Result<Settings>>> {
    let dir = private(&[".th", "schedules", id], false)?;
    let mut result = vec![];
    if !dir.try_exists()? {
        return Ok(result);
    }
    for item in fs::read_dir(&dir)? {
        let entry = item?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            result.push((|| {
                let s: Settings = read(&path)?.ok_or_else(unsafe_path)?;
                let store = Store { id, name: &s.name };
                s.validate(&s.name)?;
                if store.path("json", false)? != path {
                    return Err(unsafe_path());
                }
                Ok(s)
            })());
        }
    }
    Ok(result)
}

pub fn all(id: &str) -> Result<Vec<Settings>> {
    scan(id)?
        .into_iter()
        .filter(|item| item.as_ref().ok().is_none_or(Settings::retains_config))
        .collect()
}

pub fn directories(path: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    if owned(path, true)? {
        for e in fs::read_dir(path)? {
            let e = e?;
            if e.file_type()?.is_dir() && owned(&e.path(), true)? {
                dirs.push(e.path());
            }
        }
    }
    dirs.sort();
    Ok(dirs)
}

#[test]
fn ordinary_grants_store_null_for_secrets() {
    let grant = Grant {
        fingerprint: "approved".into(),
        activated: "2026-01-01T00:00:00Z".into(),
        cron: "0 9 * * *".into(),
        secrets: None,
    };
    let saved = json!(grant);
    assert_eq!(saved.get("secrets"), Some(&Value::Null));
    let loaded: Grant = serde_json::from_value(saved).unwrap();
    assert!(loaded.secrets.is_none());
}
