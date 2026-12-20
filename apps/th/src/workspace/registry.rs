//! Keep connections and checkout registrations in separate documents.
//! Legacy commands still use one logical map. Each ordinary mutation affects
//! one document, and each file is committed by a same-directory rename.
use super::{
    Error, File, Path, PathBuf, Result, Value, conflict, fs, home, json, lock, owned,
    registrations, write,
};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

const INDEX: &str = "workspaces/index.json";
const CONFIG: &str = "config.json";

pub(super) fn legacy_path() -> Result<PathBuf> {
    Ok(home()?.join(".config/th/config.json"))
}

fn invalid() -> Error {
    Error::new(
        4,
        "BAD_CONFIG",
        "Check the user configuration and workspace index. Preserve both files.",
    )
}

fn divergent() -> Error {
    Error::new(
        4,
        "MIGRATION_CONFLICT",
        "The old and new local records disagree. Keep both copies and resolve the conflicting change.",
    )
}

fn directory(path: &Path, create: bool) -> Result<()> {
    if create {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => File::open(path.parent().ok_or_else(invalid)?)?.sync_all()?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    if create || path.is_symlink() || path.try_exists()? {
        owned(path)?;
        if path.symlink_metadata()?.mode() & 0o022 != 0 {
            return Err(invalid());
        }
    }
    Ok(())
}

fn read(path: &Path) -> Result<Option<Value>> {
    let m = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !m.is_file() || m.nlink() != 1 || m.uid() != rustix::process::geteuid().as_raw() {
        return Err(invalid());
    }
    let v: Value = serde_json::from_slice(&fs::read(path)?)?;
    if !v.is_object() {
        return Err(invalid());
    }
    Ok(Some(v))
}

#[derive(PartialEq)]
struct Registry {
    settings: Value,
    index: Value,
}

impl Registry {
    fn split(mut settings: Value) -> Result<Self> {
        let mut index = json!({});
        for row in registrations(&settings) {
            let id = row["local_id"].as_str().ok_or_else(invalid)?;
            if index.get(id).is_some() {
                return Err(conflict());
            }
            let mut item = json!({"mode":row["mode"], "path":row["path"]});
            if row["mode"] == "team" {
                item["connection_id"] = row["connection_id"].clone();
            }
            index[id] = item;
        }
        if settings.get("personal").is_some_and(|v| !v.is_object()) {
            return Err(invalid());
        }
        settings
            .as_object_mut()
            .ok_or_else(invalid)?
            .remove("personal");
        if settings.get("teams").is_none() {
            settings["teams"] = json!({});
        }
        for team in settings["teams"]
            .as_object_mut()
            .ok_or_else(invalid)?
            .values_mut()
        {
            if team.get("workspaces").is_some_and(|v| !v.is_object()) {
                return Err(invalid());
            }
            team.as_object_mut()
                .ok_or_else(invalid)?
                .remove("workspaces");
        }
        let result = Self { settings, index };
        result.join()?;
        Ok(result)
    }

    fn join(&self) -> Result<Value> {
        let mut c = self.settings.clone();
        if c.get("personal").is_some() {
            return Err(divergent());
        }
        c["personal"] = json!({});
        let mut aliases = std::collections::HashMap::new();
        for (alias, team) in c["teams"].as_object_mut().ok_or_else(invalid)? {
            let id = team["connection_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(invalid)?;
            if aliases.insert(id.to_owned(), alias.clone()).is_some()
                || team.get("workspaces").is_some()
            {
                return Err(divergent());
            }
            team["workspaces"] = json!({});
        }
        let mut paths = std::collections::HashSet::new();
        for (id, item) in self.index.as_object().ok_or_else(invalid)? {
            let path = item["path"].as_str().ok_or_else(invalid)?;
            if !super::valid_id(id) || !Path::new(path).is_absolute() || !paths.insert(path) {
                return Err(conflict());
            }
            match (item["mode"].as_str(), item.get("connection_id")) {
                (Some("personal"), None) => c["personal"][id] = json!(path),
                (Some("team"), Some(connection)) => {
                    let alias = aliases
                        .get(connection.as_str().ok_or_else(invalid)?)
                        .ok_or_else(conflict)?;
                    c["teams"][alias]["workspaces"][id] = json!(path);
                }
                _ => return Err(invalid()),
            }
        }
        Ok(c)
    }

    // Old settings remain authoritative until both new files match exactly.
    // A crash after the first rename leaves a valid, resumable subset.
    fn load(dir: &Path, old: &Path, migrate: bool) -> Result<Self> {
        // Read the source first. A reader racing its retirement can never
        // mistake an import in progress for a brand new, empty installation.
        let source = read(old)?;
        let settings = read(&dir.join(CONFIG))?;
        let index = read(&dir.join(INDEX))?;
        if let Some(data) = source {
            let legacy = Self::split(data)?;
            if settings.as_ref().is_some_and(|s| s != &legacy.settings)
                || index.as_ref().is_some_and(|i| i != &legacy.index)
            {
                return Err(divergent());
            }
            if migrate {
                if settings.is_none() {
                    store(&dir.join(CONFIG), &legacy.settings)?;
                }
                if index.is_none() {
                    store(&dir.join(INDEX), &legacy.index)?;
                }
                if read(&dir.join(CONFIG))?.as_ref() != Some(&legacy.settings)
                    || read(&dir.join(INDEX))?.as_ref() != Some(&legacy.index)
                    || Self::split(read(old)?.ok_or_else(divergent)?)? != legacy
                {
                    return Err(divergent());
                }
                fs::remove_file(old)?;
                File::open(old.parent().ok_or_else(invalid)?)?.sync_all()?;
            }
            return Ok(legacy);
        }
        if settings.is_none() && index.is_some() {
            return Err(invalid());
        }
        let empty = Self {
            settings: settings.unwrap_or_else(|| json!({"teams":{}})),
            index: index.unwrap_or_else(|| json!({})),
        };
        if migrate {
            for (path, value) in [(CONFIG, &empty.settings), (INDEX, &empty.index)] {
                if !dir.join(path).try_exists()? {
                    store(&dir.join(path), value)?;
                }
            }
        }
        Ok(empty)
    }
}

fn store(path: &Path, data: &Value) -> Result<()> {
    write(path, &serde_json::to_vec_pretty(data)?)
}

pub fn config() -> Result<Value> {
    let dir = home()?.join(".th");
    directory(&dir, false)?;
    directory(&dir.join("workspaces"), false)?;
    let old = legacy_path()?;
    if old.try_exists()? {
        directory(old.parent().ok_or_else(invalid)?, false)?;
    }
    Registry::load(&dir, &old, false)?.join()
}

pub fn ensure_user() -> Result<()> {
    if legacy_path()?.try_exists()? {
        modify_config(|_| Ok(()))?;
    }
    Ok(())
}

pub fn modify_config<T>(f: impl FnOnce(&mut Value) -> Result<T>) -> Result<T> {
    let dir = home()?.join(".th");
    directory(&dir, true)?;
    let _guard = lock(&dir.join("registry.lock"))?;
    directory(&dir.join("workspaces"), true)?;
    let old = legacy_path()?;
    let _legacy_guard = if old.try_exists()? {
        let parent = old.parent().ok_or_else(invalid)?;
        directory(parent, false)?;
        Some(lock(&parent.join("registry.lock"))?)
    } else {
        None
    };
    let before = Registry::load(&dir, &old, true)?;
    let mut c = before.join()?;
    let result = f(&mut c)?;
    let after = Registry::split(c)?;
    if after.settings != before.settings && after.index != before.index {
        return Err(invalid());
    }
    if after.settings != before.settings {
        store(&dir.join(CONFIG), &after.settings)?;
    }
    if after.index != before.index {
        store(&dir.join(INDEX), &after.index)?;
    }
    Ok(result)
}
