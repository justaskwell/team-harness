mod migration;
mod registration;
mod registry;

pub use registry::{config, ensure_user, modify_config};

use crate::{Error, Result, git, team};
use clap::ArgMatches;
pub use registration::{by_id, diagnostics, forget, list};
use registration::{check_directory, entry, resolve};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const STATE: &str = ".git/th";
const LEGACY: &str = ".local/team-harness";
const META: &str = ".git/th/workspace.json";
const OLD_META: &str = ".local/team-harness/workspace.json";

pub fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::new(1, "HOME_REQUIRED", "Set HOME to an absolute path"))
}
pub fn lock(file: &Path) -> Result<File> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(flags.bits().cast_signed())
        .open(file)?;
    lock_file(f)
}
fn lock_file(f: File) -> Result<File> {
    let m = f.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.uid() != rustix::process::geteuid().as_raw() {
        return Err(Error::new(
            4,
            "UNSAFE_LOCK",
            "Expected an owned single-link regular lock file.",
        ));
    }
    exclusive(f)
}
fn exclusive(f: File) -> Result<File> {
    f.try_lock().map_err(|_| {
        Error::new(
            4,
            "BUSY",
            "Another process holds the lock. Check status after it finishes.",
        )
    })?;
    Ok(f)
}
pub fn write(file: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = file
        .parent()
        .ok_or_else(|| Error::input("INVALID_PATH", "Missing parent directory"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(file).map_err(|e| e.error)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}
fn owned(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(Error::new(
            4,
            "UNSAFE_DIRECTORY",
            format!("Expected an owned directory at {}", path.display()),
        ));
    }
    Ok(())
}

pub fn connection(selector: Option<&str>) -> Result<Value> {
    let c = config()?;
    let mut teams = Vec::new();
    let mut choices = Vec::new();
    if let Some(entries) = c["teams"].as_object() {
        for (alias, data) in entries {
            let id = data["connection_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::new(4, "INVALID_CONNECTION", "Missing connection ID"))?;
            choices.push(alias);
            if selector.is_none_or(|s| s == alias || s == id) {
                let mut v = data.clone();
                v["alias"] = json!(alias);
                teams.push(v);
            }
        }
    }
    match teams.len() {
        1 => Ok(teams.remove(0)),
        0 => Err(Error::new(
            3,
            "LOGIN_REQUIRED",
            "Use th login to verify the intended team",
        )
        .data(json!({"teams":choices,"next_action":"login"}))),
        _ => Err(
            Error::input("TEAM_REQUIRED", "Select a unique team with --team")
                .data(json!({"teams":choices})),
        ),
    }
}
pub fn registrations(c: &Value) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut add = |list: &Value, team: &Value, alias: Option<&str>| {
        for (id, path) in list.as_object().into_iter().flatten() {
            rows.push(json!({"local_id":id,"path":path,"team":alias,"connection_id":team["connection_id"],"mode":if alias.is_some(){"team"}else{"personal"}}));
        }
    };
    add(&c["personal"], &Value::Null, None);
    for (alias, team) in c["teams"].as_object().into_iter().flatten() {
        add(&team["workspaces"], team, Some(alias));
    }
    rows
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

pub fn state(root: &Path) -> PathBuf {
    if root
        .join(STATE)
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && root.join(LEGACY).is_dir()
    {
        return root.join(LEGACY);
    }
    root.join(STATE)
}

pub struct Workspace {
    pub root: PathBuf,
    pub binding: Value,
}
impl Workspace {
    pub fn team(&self) -> Result<Value> {
        let id = self.binding["connection_id"].as_str().ok_or_else(|| {
            Error::new(
                3,
                "TEAM_REQUIRED",
                "Select a team workspace with --workspace",
            )
        })?;
        let t = connection(Some(id))?;
        if t["connection_id"] != id {
            return Err(conflict());
        }
        Ok(t)
    }
    pub fn read_locked(&self) -> Result<File> {
        self.guard(false)
    }
    pub fn locked(&self) -> Result<File> {
        ensure_user()?;
        let guard = self.guard(true)?;
        if state(&self.root) == self.root.join(LEGACY) {
            migration::checkout(self)?;
        }
        Ok(guard)
    }
    fn guard(&self, create: bool) -> Result<File> {
        if read_binding(&self.root)? != self.binding {
            return Err(conflict());
        }
        let guard = operation_lock(&self.root, create)?;
        // A concurrent forget may have run between discovery and acquisition.
        if read_binding(&self.root)? != self.binding
            || !entry(&config()?, &self.root)?
                .is_some_and(|row| registry_matches(&row, &self.root, &self.binding))
        {
            return Err(conflict());
        }
        Ok(guard)
    }
}
// Read-only inspection and forgetting a path need no new files in the checkout.
fn operation_lock(root: &Path, create: bool) -> Result<File> {
    // Serialize the handoff from a checkout with no operation.lock to its
    // first writer. Readers must exclude that writer without creating a file.
    let dir = state(root);
    let guard = exclusive(File::open(&dir)?)?;
    check_directory(&dir, &guard)?;
    let path = dir.join("operation.lock");
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    match File::options()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(&path)
    {
        Ok(f) => lock_file(f),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => lock(&path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(guard),
        Err(e) => Err(e.into()),
    }
}
fn conflict() -> Error {
    Error::new(
        4,
        "WORKSPACE_CONFLICT",
        "Check the original directory, local ID and connection with th workspace list",
    )
}
fn read_binding(root: &Path) -> Result<Value> {
    owned(root)?;
    owned(&root.join(".git"))?;
    if !root.join(".git/HEAD").symlink_metadata()?.is_file() || root.canonicalize()? != root {
        return Err(conflict());
    }
    let storage = state(root);
    if storage == root.join(LEGACY) {
        owned(&root.join(".local"))?;
    } else if !root.join(".local").is_symlink()
        && !root.join(LEGACY).is_symlink()
        && root.join(LEGACY).is_dir()
        && (root.join(OLD_META).try_exists()? || root.join(OLD_META).is_symlink())
    {
        return Err(Error::new(
            4,
            "MIGRATION_CONFLICT",
            "Both checkout layouts contain a binding. Preserve both and compare their operation records.",
        ));
    }
    owned(&storage)?;
    let p = storage.join("workspace.json");
    let metadata = p.symlink_metadata()?;
    if !metadata.is_file()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.nlink() != 1
    {
        return Err(conflict());
    }
    let b: Value = serde_json::from_slice(&fs::read(p)?)?;
    if b["format"] != 1
        || !b["local_id"].as_str().is_some_and(valid_id)
        || !matches!(
            (b["mode"].as_str(), b["connection_id"].as_str()),
            (Some("personal"), None) | (Some("team"), Some(_))
        )
    {
        return Err(conflict());
    }
    Ok(b)
}
fn registry_matches(row: &Value, root: &Path, b: &Value) -> bool {
    row["path"] == json!(root)
        && row["mode"] == b["mode"]
        && row["local_id"] == b["local_id"]
        && row["connection_id"] == b["connection_id"]
}
pub fn find(explicit: Option<&str>) -> Result<Option<Workspace>> {
    let not_root = || {
        Error::input(
            "NOT_A_WORKSPACE",
            "--workspace must name an initialized root",
        )
    };
    let dir = explicit
        .map_or_else(env::current_dir, |s| Path::new(s).canonicalize())
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                if explicit.is_some() =>
            {
                not_root()
            }
            _ => e.into(),
        })?;
    let rows = registrations(&config()?);
    if let Some(name) = explicit {
        let target: PathBuf = std::path::absolute(name)?.components().collect();
        registration::check_redirect(&target, &dir, &rows)?;
    }
    for path in dir.ancestors() {
        let marked = [META, OLD_META].iter().any(|item| {
            let p = path.join(item);
            p.is_file() || p.is_symlink()
        });
        let registered = rows.iter().any(|row| row["path"] == json!(path));
        if marked || registered {
            let b = read_binding(path).map_err(|_| conflict())?;
            if rows
                .iter()
                .filter(|row| row["path"] == json!(path) || row["local_id"] == b["local_id"])
                .count()
                != 1
                || !rows.iter().any(|row| registry_matches(row, path, &b))
            {
                return Err(conflict());
            }
            return Ok(Some(Workspace {
                root: path.to_owned(),
                binding: b,
            }));
        }
        if explicit.is_some() {
            return Err(not_root());
        }
    }
    Ok(None)
}
fn register(c: &mut Value, root: &Path, b: &Value) -> Result<()> {
    let id = b["local_id"].as_str().ok_or_else(conflict)?;
    for row in registrations(c) {
        if registry_matches(&row, root, b) {
            // Another team can still have a conflicting row for this ID.
            continue;
        }
        if row["path"] == json!(root) {
            return Err(conflict());
        }
        if row["local_id"] == id {
            let old = Path::new(row["path"].as_str().ok_or_else(conflict)?);
            if old.try_exists()? || old.is_symlink() || row["connection_id"] != b["connection_id"] {
                return Err(conflict());
            }
        }
    }
    if b["mode"] == "team" {
        let t = c["teams"]
            .as_object_mut()
            .and_then(|teams| {
                teams
                    .values_mut()
                    .find(|v| v["connection_id"] == b["connection_id"])
            })
            .ok_or_else(conflict)?;
        t["workspaces"][id] = json!(root);
    } else {
        c["personal"][id] = json!(root);
    }
    Ok(())
}
fn seed(root: &Path) -> Result<()> {
    fs::create_dir_all(root.join(".agents/skills"))?;
    fs::create_dir_all(root.join("repositories"))?;
    fs::write(
        root.join(".gitignore"),
        "/.local/\n/repositories/\n/.agents/*\n!/.agents/skills/\n",
    )?;
    fs::write(
        root.join("AGENTS.md"),
        "# Personal workspace\n\nUse the th Skill for Team Harness tasks. Inspect available operations with `th schema --index --json`. Keep project-specific instructions with their code.\n",
    )?;
    fs::write(
        root.join("README.md"),
        "# Personal harness\n\nKeep everyday guidance in AGENTS.md and task skills in .agents/skills/. Inspect changes with th status.\n",
    )?;
    fs::write(
        root.join("repositories.yaml"),
        "version: 1\nrepositories: []\n",
    )?;
    git(
        root,
        &[
            "add",
            "--",
            ".gitignore",
            "AGENTS.md",
            "README.md",
            "repositories.yaml",
        ],
    )?;
    git(
        root,
        &[
            "-c",
            "user.name=Team Harness",
            "-c",
            "user.email=th@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Initialize personal workspace",
        ],
    )?;
    Ok(())
}
pub fn init(m: &ArgMatches, interactive: bool) -> Result<Value> {
    let selector = m.get_one::<String>("team").map(String::as_str);
    let selected = selector.map(|s| connection(Some(s))).transpose()?;
    let root = resolve(m)?;
    let fresh = if root.try_exists()? {
        owned(&root)?;
        fs::read_dir(&root)?.next().is_none()
    } else {
        true
    };
    let replace = if fresh {
        registration::recovery(&root, selected.as_ref(), interactive)?
    } else {
        None
    };
    // Never wait for a prompt or a remote service under the registry lock.
    // Acquire it before writing a new binding so a busy registry cannot leave
    // a replacement workspace paired with an old local ID.
    let (_guard, b) = modify_config(|c| {
        if resolve(m)? != root {
            return Err(conflict());
        }
        if let Some(row) = &replace {
            registration::remove(c, &root, row)?;
            if root.try_exists()? && fs::read_dir(&root)?.next().is_some() {
                return Err(conflict());
            }
            crate::schedule::retire(row["local_id"].as_str().ok_or_else(conflict)?)?;
        } else if fresh && entry(c, &root)?.is_some() {
            return Err(conflict());
        }
        if fresh && !root.try_exists()? {
            fs::create_dir_all(&root)?;
        }
        owned(&root)?;
        let guard = exclusive(File::open(&root)?)?;
        check_directory(&root, &guard)?;
        let b = if fresh {
            if fs::read_dir(&root)?.next().is_some() {
                return Err(conflict());
            }
            git(&root, &["init", "-q", "-b", "main"])?;
            fs::write(root.join(".git/info/exclude"), "/.local/\n/repositories/\n")?;
            fs::create_dir_all(root.join(STATE))?;
            fs::set_permissions(root.join(STATE), fs::Permissions::from_mode(0o700))?;
            let mut b = json!({"local_id":Uuid::new_v4().to_string(),"mode":"personal","format":1});
            if let Some(t) = &selected {
                b["mode"] = json!("team");
                b["connection_id"] = t["connection_id"].clone();
            } else {
                seed(&root)?;
            }
            write(&root.join(META), &serde_json::to_vec_pretty(&b)?)?;
            b
        } else {
            let existing = read_binding(&root).map_err(|_| conflict())?;
            if selected.is_some_and(|s| s["connection_id"] != existing["connection_id"]) {
                return Err(conflict());
            }
            existing
        };
        register(c, &root, &b)?;
        Ok((guard, b))
    })?;
    let w = Workspace {
        root: root.clone(),
        binding: b.clone(),
    };
    let _lock = w.locked()?;
    let mut result = json!({"path":root,"local_id":b["local_id"],"mode":b["mode"],"created":fresh});
    if b["mode"] == "team" {
        let t = w.team()?;
        result["team"] = team::run("init", m, &root, &t, interactive)?;
    }
    Ok(result)
}
