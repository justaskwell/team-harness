//! Reclaim only recognized artifacts. Refuse ambiguous ownership and keep every
//! publication request with its snapshot, regardless of age or connectivity.
mod installs;
use crate::{Result, Workspace, schedule::store, team, workspace};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::MetadataExt, path::Path, time::Duration};

const RETENTION: Duration = Duration::from_hours(720);

pub fn expired(path: &Path) -> bool {
    path.symlink_metadata()
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age >= RETENTION))
}
fn owned(path: &Path, dir: bool) -> bool {
    path.symlink_metadata().is_ok_and(|m| {
        m.uid() == rustix::process::geteuid().as_raw()
            && if dir {
                m.is_dir()
            } else {
                m.is_file() && m.nlink() == 1
            }
    })
}

#[derive(Default)]
struct Report {
    dry_run: bool,
    candidates: Vec<Value>,
    removed: Vec<Value>,
    protected: Vec<Value>,
    warnings: Vec<Value>,
}
impl Report {
    fn protect(&mut self, p: &Path, reason: &str) {
        self.protected.push(json!({"path":p,"reason":reason}));
    }
    fn candidate(&mut self, p: &Path, reason: &str, remove: impl FnOnce() -> std::io::Result<()>) {
        let item = json!({"path":p,"reason":reason});
        self.candidates.push(item.clone());
        if !self.dry_run {
            if remove().is_ok() {
                self.removed.push(item);
            } else {
                self.warnings
                    .push(json!({"path":p,"code":"CLEANUP_INCOMPLETE"}));
            }
        }
    }
    fn old_file(&mut self, p: &Path, reason: &str) {
        if owned(p, false) && expired(p) {
            self.candidate(p, reason, || fs::remove_file(p));
        }
    }
    fn reviews(&mut self, store: &crate::review::Store) -> Result<()> {
        for entry in fs::read_dir(&store.path)? {
            let p = entry?.path();
            if p.extension().is_some_and(|e| e == "json")
                && p.file_stem()
                    .and_then(|v| v.to_str())
                    .is_some_and(|id| store.read(id).is_ok())
            {
                if expired(&p) {
                    self.candidate(&p, "expired_unsubmitted_review", || fs::remove_file(&p));
                } else {
                    self.protect(&p, "recent_review");
                }
            } else {
                self.protect(&p, "pending_or_unverified_review");
            }
        }
        Ok(())
    }
    fn messages(&mut self, root: &Path) -> Result<()> {
        let dir = root.join("agents").join("requests");
        if !owned(&dir, true) || !owned(&root.join("agents"), true) {
            return Ok(());
        }
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if !owned(&path, false) || !expired(&path) {
                continue;
            }
            let Some(id) = path
                .file_name()
                .and_then(|p| p.to_str())
                .and_then(|p| p.strip_suffix(".json"))
                .filter(|p| th_mailbox::valid_id(p))
            else {
                continue;
            };
            match crate::agent::compact_message(id, true) {
                Ok(true) => {
                    self.candidate(
                        &path,
                        "resolved_message",
                        || match crate::agent::compact_message(id, false) {
                            Ok(true) => Ok(()),
                            _ => Err(std::io::Error::other("message changed")),
                        },
                    );
                }
                Ok(false) => self.protect(&path, "message_recovery"),
                Err(_) => self.protect(&path, "unverified_message"),
            }
        }
        Ok(())
    }
    fn connections(&mut self, root: &Path, config: &Value) -> Result<()> {
        let base = root.join("reviews");
        if !base.try_exists()? && !base.is_symlink() {
            return Ok(());
        }
        if crate::review::check(&base, true).is_err() {
            self.protect(&base, "unsafe_review_store");
            return Ok(());
        }
        for entry in fs::read_dir(&base)? {
            let p = entry?.path();
            let Some(id) = p.file_name().and_then(|v| v.to_str()).filter(|id| {
                config["teams"].as_object().is_some_and(|teams| {
                    teams.values().filter(|t| t["connection_id"] == *id).count() == 1
                })
            }) else {
                self.protect(&p, "unknown_connection");
                continue;
            };
            match crate::review::Store::connection(id, false) {
                Ok(store) => self.reviews(&store)?,
                Err(e) => self.protect(&p, &e.code),
            }
        }
        Ok(())
    }
    fn checkout(&mut self, w: &Workspace) -> Result<()> {
        let state = workspace::state(&w.root);
        let _guard = if self.dry_run {
            w.read_locked()?
        } else {
            w.locked()?
        };
        if state.join("reviews").try_exists()? || state.join("reviews").is_symlink() {
            self.reviews(&crate::review::Store::checkout(w, false)?)?;
        }
        if w.binding.mode == "team" {
            for entry in fs::read_dir(&state)? {
                let file = entry?;
                let name = file.file_name();
                let s = name.to_string_lossy();
                if s.starts_with("req-")
                    || matches!(
                        s.as_ref(),
                        "adoption.json" | "index.next" | "history-proof.json" | "target.json"
                    )
                {
                    self.protect(&file.path(), "recovery");
                }
            }
            for p in team::expired_candidates(w)? {
                self.old_file(&p, "expired_unsubmitted_preview");
            }
        }
        Ok(())
    }
    fn logs(&mut self, root: &Path, only: Option<&str>) -> Result<()> {
        let logs = root.join("logs");
        if !owned(&logs, true) {
            return Ok(());
        }
        for dir in store::directories(&logs.join("schedules"))? {
            let Some(id) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if only.is_some_and(|expected| expected != id) {
                continue;
            }
            for task in store::directories(&dir)? {
                for path in store::log_files(&task)? {
                    if !expired(&path) || path.metadata()?.len() > 65536 {
                        continue;
                    }
                    if let Ok(record) = serde_json::from_slice::<Value>(&fs::read(&path)?)
                        && record["local_id"] == id
                        && record["run_id"].is_string()
                        && let Some(name) = record["task"].as_str()
                        && task.ends_with(store::digest(&name)?)
                    {
                        self.old_file(&path, "expired_schedule_log");
                    }
                }
            }
        }
        Ok(())
    }
}
pub fn run(explicit: Option<&str>, dry_run: bool) -> Result<Value> {
    let mut report = Report {
        dry_run,
        ..Report::default()
    };
    let root = workspace::home()?.join(".th");
    let selected = explicit
        .map(|p| workspace::find(Some(p)))
        .transpose()?
        .flatten();
    if explicit.is_some() && selected.is_none() {
        return Err(crate::Error::input(
            "WORKSPACE_REQUIRED",
            "Select a registered workspace",
        ));
    }
    let only = selected.as_ref().map(|w| w.binding.local_id.as_str());
    let config = workspace::config()?;
    for row in workspace::registrations(&config)? {
        let id = row.local_id.as_str();
        if only.is_some_and(|v| v != id) {
            continue;
        }
        let path = &row.path;
        if let Err(e) = workspace::by_id(id).and_then(|w| report.checkout(&w)) {
            report.protect(path, &e.code);
        }
    }
    if owned(&root, true) {
        if only.is_none() {
            report.connections(&root, &config)?;
            if let Err(e) = report.messages(&root) {
                report
                    .warnings
                    .push(json!({"code":e.code,"scope":"messages"}));
            }
        }
        if let Err(e) = report.logs(&root, only) {
            report.warnings.push(json!({"code":e.code,"scope":"logs"}));
        }
        if only.is_none()
            && let Err(e) = installs::collect(&root, &mut report)
        {
            report
                .warnings
                .push(json!({"code":e.code,"scope":"installation"}));
        }
    }
    let data = json!({"dry_run":dry_run,"candidates":report.candidates,"removed":report.removed,
                     "protected":report.protected,"warnings":report.warnings,"retention_days":30});
    if !dry_run && !report.warnings.is_empty() {
        return Err(crate::Error::new(
            6,
            "CLEANUP_INCOMPLETE",
            "Some files were retained. Inspect warnings before retrying.",
        )
        .data(data));
    }
    Ok(data)
}
