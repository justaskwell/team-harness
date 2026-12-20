//! A registration belongs to the local path index. Its removal never deletes
//! a checkout, its operation records, a connection or a session.
use super::{
    ArgMatches, Error, File, LEGACY, MetadataExt, Path, PathBuf, Result, STATE, Value, Workspace,
    config, conflict, exclusive, fs, json, modify_config, operation_lock, owned, read_binding,
    registrations, registry, registry_matches, state,
};
use crate::page;
use std::{io, path};

pub fn list(m: &ArgMatches) -> Result<Value> {
    let mut result = page(m, storage_rows()?)?;
    result["user_migration_pending"] = json!(registry::legacy_path()?.try_exists()?);
    Ok(result)
}

fn storage_status(row: &Value) -> &'static str {
    let path = Path::new(row["path"].as_str().unwrap_or_default());
    if !path.exists() && !path.is_symlink() {
        return "unavailable";
    }
    if !read_binding(path).is_ok_and(|b| registry_matches(row, path, &b)) {
        return "blocked";
    }
    if state(path) == path.join(LEGACY) {
        "migration_pending"
    } else {
        "current"
    }
}

fn storage_rows() -> Result<Vec<Value>> {
    let mut rows = registrations(&config()?);
    for row in &mut rows {
        let status = storage_status(row);
        row["storage"] = json!(status);
        row["legacy_state_required"] = match status {
            "migration_pending" => json!(true),
            "current" => json!(false),
            _ => Value::Null,
        };
    }
    Ok(rows)
}

pub fn diagnostics(w: Option<&Workspace>) -> Result<Value> {
    let rows = storage_rows()?;
    Ok(json!({
        "user_migration_pending": registry::legacy_path()?.try_exists()?,
        "workspace_migration_pending": w.is_some_and(|w| state(&w.root)==w.root.join(LEGACY)),
        "registrations":rows
    }))
}

/// A callback cannot migrate, infer a path from cwd or re-register a missing checkout.
pub fn by_id(id: &str) -> Result<Workspace> {
    if registry::legacy_path()?.try_exists()? {
        return Err(Error::new(
            4,
            "MIGRATION_REQUIRED",
            "Migrate the user configuration before scheduling",
        ));
    }
    let row = registrations(&config()?)
        .into_iter()
        .find(|row| row["local_id"] == id)
        .ok_or_else(|| {
            Error::new(
                4,
                "WORKSPACE_UNREGISTERED",
                "No registration for this local ID",
            )
        })?;
    let root = PathBuf::from(row["path"].as_str().ok_or_else(conflict)?);
    if !root.try_exists()? {
        return Err(Error::new(
            4,
            "WORKSPACE_UNAVAILABLE",
            "The registered directory is unavailable",
        ));
    }
    let binding = read_binding(&root).map_err(|_| conflict())?;
    if !registry_matches(&row, &root, &binding) {
        return Err(conflict());
    }
    if state(&root) != root.join(STATE) {
        return Err(Error::new(
            4,
            "MIGRATION_REQUIRED",
            "Migrate this workspace before scheduling",
        ));
    }
    Ok(Workspace { root, binding })
}

// Missing directories still have a canonical registry key. Resolve their
// existing prefix without creating anything or following a link at the root.
pub(super) fn resolve(m: &ArgMatches) -> Result<PathBuf> {
    let name = m.get_one::<String>("directory").unwrap();
    let target: PathBuf = path::absolute(name)?.components().collect();
    if target.is_symlink() {
        return Err(conflict());
    }
    let mut base = target.as_path();
    while !base.try_exists()? {
        if base.is_symlink() || base.file_name().is_none() {
            return Err(conflict());
        }
        base = base.parent().ok_or_else(conflict)?;
    }
    let mut root = base.canonicalize()?;
    if base != target {
        root.push(target.strip_prefix(base).map_err(|_| conflict())?);
    }
    if root != target {
        check_redirect(&target, &root, &registrations(&config()?))?;
    }
    if root.to_str().is_none() {
        return Err(conflict());
    }
    Ok(root)
}

pub(super) fn check_redirect(target: &Path, root: &Path, rows: &[Value]) -> Result<()> {
    // A replaced parent link can redirect a previously registered name to
    // another checkout. Check the name before each link is followed, while
    // still accepting harmless aliases of the system temporary directory.
    if root != target {
        for link in target.ancestors().filter(|p| p.is_symlink()) {
            let parent = link.parent().ok_or_else(conflict)?;
            let raw = parent
                .canonicalize()?
                .join(target.strip_prefix(parent).map_err(|_| conflict())?);
            let name = raw.to_str().ok_or_else(conflict)?;
            if raw != root && rows.iter().any(|row| row["path"] == name) {
                return Err(conflict());
            }
        }
    }
    Ok(())
}

pub(super) fn check_directory(root: &Path, guard: &File) -> Result<()> {
    let held = guard.metadata()?;
    let current = root.symlink_metadata()?;
    if (held.dev(), held.ino()) != (current.dev(), current.ino()) || root.canonicalize()? != root {
        return Err(conflict());
    }
    Ok(())
}

// Require an unambiguous path and local identity, even across connections.
pub(super) fn entry(c: &Value, root: &Path) -> Result<Option<Value>> {
    let rows = registrations(c);
    let path = json!(root);
    let Some(row) = rows.iter().find(|r| r["path"] == path) else {
        return Ok(None);
    };
    if rows
        .iter()
        .filter(|r| r["path"] == path || r["local_id"] == row["local_id"])
        .count()
        != 1
        || row["local_id"].as_str().is_none_or(str::is_empty)
        || (row["mode"] == "team" && row["connection_id"].as_str().is_none_or(str::is_empty))
    {
        return Err(conflict());
    }
    Ok(Some(row.clone()))
}

// Called under the registry lock. Use the full snapshot so a different
// connection or a new registration can never be removed by an old prompt.
pub(super) fn remove(c: &mut Value, root: &Path, row: &Value) -> Result<()> {
    if entry(c, root)?.as_ref() != Some(row) {
        return Err(conflict());
    }
    let list = match row["team"].as_str() {
        Some(team) => &mut c["teams"][team]["workspaces"],
        None => &mut c["personal"],
    };
    list.as_object_mut()
        .ok_or_else(conflict)?
        .remove(row["local_id"].as_str().ok_or_else(conflict)?);
    Ok(())
}

pub fn forget(m: &ArgMatches) -> Result<Value> {
    let root = resolve(m)?;
    let stale = m.get_one::<String>("stale");
    let Some(mut row) = entry(&config()?, &root)? else {
        return Ok(json!({"path":root,"forgotten":false}));
    };
    if stale.is_some_and(|id| row["local_id"] != id.as_str()) {
        return Err(conflict());
    }
    modify_config(|c| {
        if resolve(m)? != root {
            return Err(conflict());
        }
        remove(c, &root, &row)?;
        if !root.try_exists()? {
            crate::schedule::retire(row["local_id"].as_str().ok_or_else(conflict)?)?;
            return Ok((None, None));
        }
        owned(&root)?;
        let directory = exclusive(File::open(&root)?)?;
        check_directory(&root, &directory)?;
        let operation = if fs::read_dir(&root)?.next().is_some() {
            if stale.is_some() {
                return Err(conflict());
            }
            let binding = read_binding(&root).map_err(|_| conflict())?;
            let operation = Some(operation_lock(&root, false)?);
            if !registry_matches(&row, &root, &binding) || read_binding(&root)? != binding {
                return Err(conflict());
            }
            operation
        } else {
            None
        };
        crate::schedule::retire(row["local_id"].as_str().ok_or_else(conflict)?)?;
        // Keep both guards until the atomic registry write has completed.
        Ok((Some(directory), operation))
    })?;
    row["forgotten"] = json!(true);
    Ok(row)
}

pub(super) fn recovery(
    root: &Path,
    selected: Option<&Value>,
    interactive: bool,
) -> Result<Option<Value>> {
    let Some(mut row) = entry(&config()?, root)? else {
        return Ok(None);
    };
    let mut retry = vec![json!("init"), json!(root)];
    if !row["team"].is_null() {
        retry.extend([json!("--team"), row["team"].clone()]);
    }
    if selected.map(|team| &team["connection_id"])
        != row.get("connection_id").filter(|id| !id.is_null())
    {
        row["retry_args"] = json!(retry);
        return Err(Error::new(4, "WORKSPACE_CONFLICT", "The requested workspace differs from the old registration. Check the original target with th workspace list.").data(row));
    }
    if !interactive {
        row["next_action"] = json!("workspace.forget");
        row["forget_args"] = json!(["workspace", "forget", root, "--stale", row["local_id"]]);
        row["retry_args"] = json!(retry);
        return Err(Error::new(4, "STALE_REGISTRATION", "This registered directory is missing or empty. To start over, forget this stale registration and retry init.").data(row));
    }
    let directory = &row["path"];
    let scope = row["team"].as_str().unwrap_or("personal");
    eprint!(
        "The registered directory {directory} is empty or missing. Forget the local registration for {scope:?} and initialize again? [y/N] "
    );
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        return Err(Error::input("CANCELLED", "Kept the original registration."));
    }
    Ok(Some(row))
}
