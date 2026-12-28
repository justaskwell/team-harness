//! One offline cutover, owned by the listener before it admits any work.
//! Normal readers only deserialize Binding. No delivery can select an old address.
use super::{Binding, FORMAT, Record, Registry, invalid, read, root};
use crate::agent::{endpoint::Host, gemini::Desktop};
use crate::{Error, Result, daemon, workspace};
use rustix::fs::{OFlags, RenameFlags, renameat_with};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, Permissions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Deserialize)]
struct Header {
    format: u8,
}

// A missing Gemini field was the specific v1 representation of Codex.
// Null, a second tag and partial native proofs must never select that host.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Address {
    thread: String,
    cwd: PathBuf,
    project: PathBuf,
    account: String,
    #[serde(default, deserialize_with = "desktop")]
    gemini: Option<Desktop>,
}

fn desktop<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Desktop>, D::Error> {
    Desktop::deserialize(d).map(Some)
}

#[derive(Deserialize, Serialize)]
#[serde(try_from = "Address")]
struct Converted(Binding);

impl TryFrom<Address> for Converted {
    type Error = &'static str;
    fn try_from(old: Address) -> std::result::Result<Self, Self::Error> {
        let b = Binding {
            host: old.gemini.map_or(Host::Codex, Host::Gemini),
            thread: old.thread,
            account: old.account,
            cwd: old.cwd,
            project: old.project,
        };
        if !b.valid_address()
            || b.account.len() != 64
            || !b.account.bytes().all(|c| c.is_ascii_hexdigit())
            || [&b.cwd, &b.project]
                .iter()
                .any(|p| p.as_os_str().as_encoded_bytes().contains(&0))
        {
            return Err("invalid original address");
        }
        Ok(Self(b))
    }
}

// Typed decoding rejects duplicate fields but can normalize sets or fill
// an omitted optional field. Independently compare the complete JSON values
// allowing only the format number and the explicit address tag to change.
fn verify_changes(original: &[u8], output: Vec<u8>) -> Result<Vec<u8>> {
    fn tag(value: &mut Value) -> Result<()> {
        let obj = value.as_object_mut().ok_or_else(invalid)?;
        let host = obj
            .remove("gemini")
            .map_or_else(|| json!("codex"), |g| json!({"gemini":g}));
        obj.insert("host".into(), host);
        Ok(())
    }
    let mut expected: Value = serde_json::from_slice(original)?;
    let obj = expected.as_object_mut().ok_or_else(invalid)?;
    obj.insert("format".into(), json!(FORMAT));
    if let Some(peers) = obj.get_mut("peers") {
        for peer in peers.as_array_mut().ok_or_else(invalid)? {
            tag(peer.get_mut("binding").ok_or_else(invalid)?)?;
        }
    } else {
        for key in ["sender", "recipient"] {
            let value = obj.get_mut(key).ok_or_else(invalid)?;
            if !value.is_null() {
                tag(value)?;
            }
        }
    }
    if expected != serde_json::from_slice::<Value>(&output)? {
        return Err(invalid());
    }
    Ok(output)
}

fn registry(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut reg: Registry<Converted> = serde_json::from_slice(bytes)?;
    if reg.format != 1
        || reg
            .peers
            .iter()
            .any(|p| !p.teams.is_empty() && p.binding.0.uses_window())
    {
        return Err(invalid());
    }
    reg.format = FORMAT;
    let output = serde_json::to_vec(&reg)?;
    serde_json::from_slice::<Registry>(&output)?.validate()?;
    verify_changes(bytes, output)
}

fn request(id: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    let mut r: Record<Converted> = serde_json::from_slice(bytes)?;
    if r.format != 1
        || r.route.is_some()
            && [&r.sender, &r.recipient]
                .into_iter()
                .flatten()
                .any(|b| b.0.uses_window())
    {
        return Err(invalid());
    }
    r.format = FORMAT;
    let output = serde_json::to_vec(&r)?;
    serde_json::from_slice::<Record>(&output)?.validate(id)?;
    verify_changes(bytes, output)
}

const LIMIT: u64 = 8 * 1024 * 1024;

#[derive(PartialEq)]
struct Entry {
    device: u64,
    inode: u64,
    mode: u32,
    size: u64,
    modified: SystemTime,
    change: (i64, i64),
}

type Tree = BTreeMap<PathBuf, Entry>;

fn inventory(base: &Path) -> Result<Tree> {
    let mut paths = vec![PathBuf::new()];
    let mut tree = Tree::new();
    while let Some(path) = paths.pop() {
        let file = base.join(&path);
        let meta = file.symlink_metadata()?;
        let mode = meta.mode() & 0o7777;
        if meta.is_dir() {
            if !matches!(
                path.to_str(),
                Some("" | "locks" | "access" | "backoff" | "requests" | "resolved")
            ) || mode != 0o700
            {
                return Err(invalid());
            }
            workspace::directory(&file, false)?;
            for item in fs::read_dir(&file)? {
                paths.push(path.join(item?.file_name()));
            }
        } else if !daemon::private_file(&file)?
            || !matches!(mode, 0o400 | 0o600)
            || meta.len() > LIMIT
            || path.components().count() == 1 && path != Path::new("registry.json")
        {
            return Err(invalid());
        }
        tree.insert(
            path,
            Entry {
                device: meta.dev(),
                inode: meta.ino(),
                mode,
                size: meta.len(),
                modified: meta.modified()?,
                change: (meta.ctime(), meta.ctime_nsec()),
            },
        );
    }
    Ok(tree)
}

fn open_source(path: &Path, info: &Entry) -> Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed())
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || (meta.dev(), meta.ino(), meta.len()) != (info.device, info.inode, info.size)
    {
        return Err(invalid());
    }
    Ok(file)
}

fn lock_source(base: &Path, path: &Path, info: &Entry) -> Result<File> {
    let file = open_source(&base.join(path), info)?;
    file.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => Error::new(4, "BUSY", "An agent writer is active."),
        fs::TryLockError::Error(e) => e.into(),
    })?;
    Ok(file)
}

// The previous daemon (including its transfer writers) has drained. Every
// foreground mutation takes the registry or retry-deadline lock. Pin these
// gates, and probe remaining leases individually. History can contain more
// lock files than the login service's descriptor limit.
fn writers(base: &Path, tree: &Tree) -> Result<Vec<File>> {
    let mut guards = Vec::new();
    for gate in ["locks/registry", "locks/retry-deadline"] {
        let path = Path::new(gate);
        if let Some(info) = tree.get(path) {
            guards.push(lock_source(base, path, info)?);
        }
    }
    for (path, info) in tree {
        if path.parent() == Some(Path::new("locks"))
            && !matches!(
                path.to_str(),
                Some("locks/registry" | "locks/retry-deadline")
            )
        {
            drop(lock_source(base, path, info)?);
        }
    }
    Ok(guards)
}

fn copy_verified(source: &Path, dest: &Path, tree: &Tree) -> Result<()> {
    for (path, info) in tree {
        let to = dest.join(path);
        if info.mode == 0o700 {
            workspace::directory(&to, true)?;
            continue;
        }
        let mut raw = Vec::new();
        open_source(&source.join(path), info)?
            .take(LIMIT + 1)
            .read_to_end(&mut raw)?;
        if raw.len() as u64 != info.size {
            return Err(invalid());
        }
        let output = if path == Path::new("registry.json") {
            registry(&raw)?
        } else if path.starts_with("requests") {
            let id = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".json"))
                .ok_or_else(invalid)?;
            request(id, &raw)?
        } else {
            raw
        };
        if output.len() as u64 > LIMIT {
            return Err(invalid());
        }
        workspace::write(&to, &output)?;
        let file = File::open(&to)?;
        // Keep the original retention clock for compaction and recovery.
        file.set_modified(info.modified)?;
        file.set_permissions(Permissions::from_mode(info.mode))?;
        file.sync_all()?;
        if fs::read(&to)? != output {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn empty_store(base: &Path) -> Result<()> {
    // An interrupted or manually copied store without a registry must never
    // acquire a different device ID over existing receipts.
    if base.try_exists()? {
        for entry in fs::read_dir(base)? {
            let entry = entry?;
            if entry.file_name() != "locks" {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

fn migrate(base: &Path) -> Result<()> {
    let Some(header) = read::<Header>(&base.join("registry.json"))? else {
        return empty_store(base);
    };
    if header.format == FORMAT {
        return Ok(());
    }
    if header.format != 1 {
        return Err(invalid());
    }
    let parent = base.parent().ok_or_else(invalid)?;
    let dir = File::open(parent)?;
    let tree = inventory(base)?;
    let guards = writers(base, &tree)?;
    let staged = tempfile::Builder::new()
        .prefix("agents-before-v2-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    copy_verified(base, staged.path(), &tree)?;
    if inventory(base)? != tree || inventory(staged.path())?.keys().ne(tree.keys()) {
        return Err(invalid());
    }
    dir.sync_all()?;
    // Disarm cleanup *before* exchange. Even an I/O error following the rename
    // must leave the original directory intact. Never emulate this in two moves.
    let backup = staged.keep();
    let name = base.file_name().ok_or_else(invalid)?;
    let other = backup.file_name().ok_or_else(invalid)?;
    renameat_with(&dir, name, &dir, other, RenameFlags::EXCHANGE).map_err(std::io::Error::from)?;
    dir.sync_all()?;
    drop(guards);
    Ok(())
}

pub(in crate::agent) fn prepare() -> Result<()> {
    migrate(&root(false)?)
}

#[cfg(test)]
mod tests;
