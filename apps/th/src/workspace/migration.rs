//! Checkout records are one atomic unit. Keeping the same inodes matters:
//! recovery can own .git/index.lock through a hard link to index.next.
use super::{
    Error, File, LEGACY, MetadataExt, Path, Result, STATE, Workspace, conflict, read_binding,
};
use rustix::fs::{CWD, RenameFlags, renameat_with};

fn invalid() -> Error {
    Error::new(
        4,
        "MIGRATION_CONFLICT",
        "Cannot verify all legacy records for this workspace. Keep the original files and inspect the binding and pending operations.",
    )
}

fn verify_records(dir: &Path, ws: &Workspace) -> Result<()> {
    let mut records = Vec::new();
    for entry in dir.read_dir()? {
        let entry = entry?;
        let metadata = entry.path().symlink_metadata()?;
        if metadata.uid() != rustix::process::geteuid().as_raw()
            || !(metadata.is_file() || metadata.is_dir())
        {
            return Err(invalid());
        }
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
            continue;
        };
        if !matches!(stem, "target" | "history-proof" | "adoption")
            && !["review-", "req-", "p_"]
                .iter()
                .any(|p| stem.starts_with(p))
        {
            continue;
        }
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(invalid());
        }
        records.push(stem.to_owned());
    }
    if !records.is_empty() {
        if ws.binding["mode"] != "team" {
            return Err(invalid());
        }
        crate::team::verify_storage(ws, dir, &records).map_err(|_| invalid())?;
    }
    Ok(())
}

pub(super) fn checkout(ws: &Workspace) -> Result<()> {
    let from = ws.root.join(LEGACY);
    let to = ws.root.join(STATE);
    let source = File::open(&from)?;
    let original = source.metadata()?;
    if original.mode() & 0o022 != 0 {
        return Err(invalid());
    }
    verify_records(&from, ws)?;
    if read_binding(&ws.root)? != ws.binding {
        return Err(conflict());
    }
    // A single non-replacing rename inside this checkout is the switch.
    // Before it the entire original is available, after it the complete
    // verified directory is durable in Git's private storage. Cross-device
    // copies cannot preserve an active index lock, so fail closed.
    source.sync_all()?;
    renameat_with(CWD, &from, CWD, &to, RenameFlags::NOREPLACE).map_err(|_| invalid())?;
    File::open(ws.root.join(".git"))?.sync_all()?;
    File::open(ws.root.join(".local"))?.sync_all()?;
    let moved = to.symlink_metadata()?;
    if (moved.dev(), moved.ino()) != (original.dev(), original.ino())
        || read_binding(&ws.root)? != ws.binding
    {
        return Err(conflict());
    }
    Ok(())
}
