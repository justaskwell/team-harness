//! Keep connections and checkout registrations in separate documents.
//! Commands use one logical map. Each ordinary mutation affects
//! one document, and each file is committed by a same-directory rename.
use super::{
    Error, File, Path, Result, Value, conflict, fs, home, json, lock, owned, registrations, write,
};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

const INDEX: &str = "workspaces/index.json";
const CONFIG: &str = "config.json";

pub(super) fn invalid() -> Error {
    Error::new(
        4,
        "BAD_CONFIG",
        "Check the user configuration and workspace index. Preserve both files.",
    )
}

pub(crate) fn directory(path: &Path, create: bool) -> Result<()> {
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

struct Registry {
    settings: Value,
    index: Value,
}

impl Registry {
    fn split(mut settings: Value) -> Result<Self> {
        let mut index = json!({});
        for row in registrations(&settings)? {
            let id = &row.local_id;
            if index.get(id).is_some() {
                return Err(conflict());
            }
            let mut item = json!({"mode":row.mode, "path":row.path});
            if row.mode == "team" {
                item["connection_id"] = json!(row.connection_id);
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
        result.join(None)?;
        Ok(result)
    }

    fn join(&self, mut blockers: Option<&mut Vec<Value>>) -> Result<Value> {
        let mut c = self.settings.clone();
        if c.get("personal").is_some() {
            return Err(invalid());
        }
        c["personal"] = json!({});
        let mut aliases = std::collections::HashMap::new();
        let mut excluded = std::collections::HashSet::new();
        for (alias, team) in c["teams"].as_object_mut().ok_or_else(invalid)? {
            // The identity map must remain complete and unambiguous, even
            // for a connection whose details cannot currently be decoded.
            let connection = team["connection_id"]
                .as_str()
                .filter(|s| super::valid_id(s))
                .ok_or_else(invalid)?;
            if alias.is_empty()
                || alias.chars().any(char::is_control)
                || aliases
                    .insert(connection.to_owned(), alias.clone())
                    .is_some()
                || team.get("workspaces").is_some()
            {
                return Err(invalid());
            }
            if let Err(e) = super::TeamConnection::decode(team.clone()) {
                let Some(issues) = blockers.as_deref_mut() else {
                    return Err(e);
                };
                issues.push(json!({"code":e.code,"connection_id":connection}));
                excluded.insert(alias.clone());
            }
            team["workspaces"] = json!({});
        }
        let mut paths = std::collections::HashSet::new();
        for (id, item) in self.index.as_object().ok_or_else(invalid)? {
            let row: super::model::IndexEntry =
                serde_json::from_value(item.clone()).map_err(|_| invalid())?;
            let path = row.path;
            if !super::valid_id(id)
                || !path.is_absolute()
                || path
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
                || !paths.insert(path.clone())
            {
                return Err(conflict());
            }
            if !super::model::valid_mode(&row.mode, row.connection_id.as_deref())
                || item.get("connection_id").is_some() != row.connection_id.is_some()
            {
                return Err(invalid());
            }
            if let Some(connection) = row.connection_id {
                let alias = aliases.get(&connection).ok_or_else(conflict)?;
                c["teams"][alias]["workspaces"][id] = json!(path);
            } else {
                c["personal"][id] = json!(path);
            }
        }
        // Remove blocked connections only after validating every index row,
        // including duplicate paths across otherwise healthy teams.
        for alias in excluded {
            c["teams"]
                .as_object_mut()
                .ok_or_else(invalid)?
                .remove(&alias);
        }
        Ok(c)
    }

    fn load(dir: &Path, create: bool) -> Result<Self> {
        let settings = read(&dir.join(CONFIG))?;
        let index = read(&dir.join(INDEX))?;
        if settings.is_none() && index.is_some() {
            return Err(invalid());
        }
        let registry = Self {
            settings: settings.unwrap_or_else(|| json!({"teams":{}})),
            index: index.unwrap_or_else(|| json!({})),
        };
        if create {
            for (path, value) in [(CONFIG, &registry.settings), (INDEX, &registry.index)] {
                if !dir.join(path).try_exists()? {
                    store(&dir.join(path), value)?;
                }
            }
        }
        Ok(registry)
    }
}

fn store(path: &Path, data: &Value) -> Result<()> {
    write(path, &serde_json::to_vec_pretty(data)?)
}

fn snapshot() -> Result<Registry> {
    let dir = home()?.join(".th");
    directory(&dir, false)?;
    directory(&dir.join("workspaces"), false)?;
    Registry::load(&dir, false)
}

pub fn config() -> Result<Value> {
    snapshot()?.join(None)
}

pub(super) fn schedule_config() -> Result<Value> {
    snapshot()?.join(Some(&mut vec![]))
}

pub(crate) fn schedule_rows(blockers: &mut Vec<Value>) -> Result<Vec<super::Registration>> {
    registrations(&snapshot()?.join(Some(blockers))?)
}

pub fn modify_config<T>(f: impl FnOnce(&mut Value) -> Result<T>) -> Result<T> {
    let dir = home()?.join(".th");
    directory(&dir, true)?;
    let _guard = lock(&dir.join("registry.lock"))?;
    directory(&dir.join("workspaces"), true)?;
    let before = Registry::load(&dir, true)?;
    let mut c = before.join(None)?;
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
