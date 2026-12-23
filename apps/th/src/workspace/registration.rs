//! A registration belongs to the local path index. Its removal never deletes
//! a checkout, its operation records, a connection or a session.
use super::{
    ArgMatches, Error, File, MetadataExt, Path, PathBuf, Result, Value, Workspace, config,
    conflict, exclusive, fs, json, modify_config, operation_lock, owned, read_binding,
    registrations, registry_matches,
};
use super::{Registration, TeamConnection};
use crate::page;
use std::path;

pub fn list(m: &ArgMatches) -> Result<Value> {
    page(m, storage_rows()?)
}

fn storage_status(row: &Registration) -> &'static str {
    let path = &row.path;
    if !path.exists() && !path.is_symlink() {
        return "unavailable";
    }
    if !read_binding(path).is_ok_and(|b| registry_matches(row, path, &b)) {
        return "blocked";
    }
    "current"
}

fn storage_rows() -> Result<Vec<Value>> {
    let mut rows = vec![];
    for registration in registrations(&config()?)? {
        let status = storage_status(&registration);
        let mut row = json!(registration);
        row["storage"] = json!(status);
        rows.push(row);
    }
    Ok(rows)
}

pub fn diagnostics() -> Result<Value> {
    Ok(json!({"registrations":storage_rows()?}))
}

/// A callback cannot infer a path from cwd or re-register a missing checkout.
pub fn by_id(id: &str) -> Result<Workspace> {
    by_id_using(id, config)
}

pub fn scheduled_by_id(id: &str) -> Result<Workspace> {
    by_id_using(id, super::registry::schedule_config)
}

fn by_id_using(id: &str, read_registry: fn() -> Result<Value>) -> Result<Workspace> {
    let row = registrations(&read_registry()?)?
        .into_iter()
        .find(|row| row.local_id == id)
        .ok_or_else(|| {
            Error::new(
                4,
                "WORKSPACE_UNREGISTERED",
                "No registration for this local ID",
            )
        })?;
    let root = row.path.clone();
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
    Ok(Workspace {
        root,
        binding,
        read_registry,
    })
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
        check_redirect(&target, &root, &registrations(&config()?)?)?;
    }
    if root.to_str().is_none() {
        return Err(conflict());
    }
    Ok(root)
}

pub(super) fn check_redirect(target: &Path, root: &Path, rows: &[Registration]) -> Result<()> {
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
            if raw != root && rows.iter().any(|row| row.path == Path::new(name)) {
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
pub(super) fn entry(c: &Value, root: &Path) -> Result<Option<Registration>> {
    let rows = registrations(c)?;

    let Some(row) = rows.iter().find(|r| r.path == root) else {
        return Ok(None);
    };
    if rows
        .iter()
        .filter(|r| r.path == root || r.local_id == row.local_id)
        .count()
        != 1
    {
        return Err(conflict());
    }
    Ok(Some(row.clone()))
}

// Called under the registry lock. Use the full snapshot so a different
// connection or a new registration can never be removed by an old prompt.
pub(super) fn remove(c: &mut Value, root: &Path, row: &Registration) -> Result<()> {
    if entry(c, root)?.as_ref() != Some(row) {
        return Err(conflict());
    }
    let list = match row.team.as_deref() {
        Some(team) => &mut c["teams"][team]["workspaces"],
        None => &mut c["personal"],
    };
    list.as_object_mut()
        .ok_or_else(conflict)?
        .remove(&row.local_id);
    Ok(())
}

pub fn forget(m: &ArgMatches) -> Result<Value> {
    let root = resolve(m)?;
    let stale = m.get_one::<String>("stale");
    let Some(row) = entry(&config()?, &root)? else {
        return Ok(json!({"path":root,"forgotten":false}));
    };
    if stale.is_some_and(|id| row.local_id != id.as_str()) {
        return Err(conflict());
    }
    modify_config(|c| {
        if resolve(m)? != root {
            return Err(conflict());
        }
        remove(c, &root, &row)?;
        if !root.try_exists()? {
            crate::schedule::retire(&row.local_id)?;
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
        crate::schedule::retire(&row.local_id)?;
        // Keep both guards until the atomic registry write has completed.
        Ok((Some(directory), operation))
    })?;
    // The new index and any revoked grants are visible before reconciliation.
    let _ = crate::daemon::query("reload");
    let mut row = json!(row);
    row["forgotten"] = json!(true);
    Ok(row)
}

pub(super) fn recovery(
    root: &Path,
    selected: Option<&TeamConnection>,
    interactive: bool,
) -> Result<Option<Registration>> {
    let Some(row) = entry(&config()?, root)? else {
        return Ok(None);
    };
    let mut retry = vec![json!("init"), json!(root)];
    if let Some(team) = &row.team {
        retry.extend([json!("--team"), json!(team)]);
    }
    if selected.map(|team| &team.connection_id) != row.connection_id.as_ref() {
        let mut data = json!(row);
        data["retry_args"] = json!(retry);
        return Err(Error::new(4,"WORKSPACE_CONFLICT","The requested workspace differs from the old registration. Check the original target with th workspace list.").data(data));
    }
    if !interactive {
        let mut data = json!(row);
        data["next_action"] = json!("workspace.forget");
        data["forget_args"] = json!(["workspace", "forget", root, "--stale", row.local_id]);
        data["retry_args"] = json!(retry);
        return Err(Error::new(4, "STALE_REGISTRATION", "This registered directory is missing or empty. To start over, forget this stale registration and retry init.").data(data));
    }
    let directory = json!(row.path);
    let scope = row.team.as_deref().unwrap_or("personal");
    let answer = crate::runtime::prompt(&format!(
        "The registered directory {directory} is empty or missing. Forget the local registration for {scope:?} and initialize again? [y/N]"
    ))?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        return Err(Error::input("CANCELLED", "Kept the original registration."));
    }
    Ok(Some(row))
}
