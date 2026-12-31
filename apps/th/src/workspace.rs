mod model;
pub mod template;
pub use model::{Binding, Registration, TeamConnection};
mod registration;
mod registry;

pub use registry::{config, modify_config};
pub(crate) use registry::{directory, schedule_rows};

use crate::{Error, Result, git, team};
use clap::ArgMatches;
pub use registration::{by_id, diagnostics, forget, list, scheduled_by_id};
use registration::{check_directory, entry, resolve};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const STATE: &str = ".git/th";
const META: &str = ".git/th/workspace.json";
pub fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::new(1, "HOME_REQUIRED", "Set HOME to an absolute path"))
}
// Only retry admission. Never repeat the operation or wait on a task lease.
// A sibling may still hold the checkout across a network fetch. Keep the
// budget below one cron minute and give short launches a quick handoff.
fn wait_for_checkout(budget: Duration, mut acquire: impl FnMut() -> Result<File>) -> Result<File> {
    let until = Instant::now() + budget;
    let mut delay = Duration::from_millis(25);
    loop {
        let busy = match acquire() {
            Err(e) if e.code == "BUSY" => e,
            result => return result,
        };
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(busy);
        }
        std::thread::sleep(delay.min(remaining));
        if Instant::now() >= until {
            return Err(busy);
        }
        delay = (delay * 2).min(Duration::from_millis(250));
    }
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
    f.try_lock().map_err(|error| {
        if let std::fs::TryLockError::Error(io) = error {
            return io.into();
        }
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

pub fn connection(selector: Option<&str>) -> Result<TeamConnection> {
    connection_from(&config()?, selector)
}

fn connection_from(c: &Value, selector: Option<&str>) -> Result<TeamConnection> {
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
        1 => TeamConnection::decode(teams.remove(0)),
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
pub fn registrations(c: &Value) -> Result<Vec<Registration>> {
    let mut rows = Vec::new();
    let mut add = |list: &Value, team: Option<(&String, String)>| -> Result<()> {
        for (id, path) in list.as_object().into_iter().flatten() {
            rows.push(Registration {
                local_id: id.clone(),
                path: PathBuf::from(path.as_str().ok_or_else(conflict)?),
                team: team.as_ref().map(|t| t.0.clone()),
                connection_id: team.as_ref().map(|t| t.1.clone()),
                mode: if team.is_some() { "team" } else { "personal" }.to_owned(),
            });
        }
        Ok(())
    };
    add(&c["personal"], None)?;
    for (alias, data) in c["teams"].as_object().into_iter().flatten() {
        add(
            &data["workspaces"],
            Some((alias, TeamConnection::decode(data.clone())?.connection_id)),
        )?;
    }
    Ok(rows)
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

pub fn state(root: &Path) -> PathBuf {
    root.join(STATE)
}

pub struct Workspace {
    pub root: PathBuf,
    pub binding: Binding,
    // Revalidate with the same registry view used to select the checkout.
    read_registry: fn() -> Result<Value>,
}
impl Workspace {
    pub fn team(&self) -> Result<TeamConnection> {
        let id = self.binding.connection_id.as_deref().ok_or_else(|| {
            Error::new(
                3,
                "TEAM_REQUIRED",
                "Select a team workspace with --workspace",
            )
        })?;
        let t = connection_from(&(self.read_registry)()?, Some(id))?;
        if t.connection_id != id {
            return Err(conflict());
        }
        Ok(t)
    }
    pub fn read_locked(&self) -> Result<File> {
        self.guard(false)
    }
    pub fn locked(&self) -> Result<File> {
        self.guard(true)
    }
    // These environment values are a wait hint only. They confer no rights.
    pub fn task_context(&self) -> bool {
        env::var_os("TH_WORKSPACE_ROOT").as_deref() == Some(self.root.as_os_str())
            && env::var("TH_RUN_ID").is_ok_and(|id| Uuid::try_parse(&id).is_ok())
    }
    pub fn scheduled_lock(&self, create: bool) -> Result<File> {
        wait_for_checkout(Duration::from_secs(15), || self.guard(create))
    }
    fn guard(&self, create: bool) -> Result<File> {
        if read_binding(&self.root)? != self.binding {
            return Err(conflict());
        }
        let guard = operation_lock(&self.root, create)?;
        // A concurrent forget may have run between discovery and acquisition.
        if read_binding(&self.root)? != self.binding
            || !entry(&(self.read_registry)()?, &self.root)?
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
pub fn read_binding(root: &Path) -> Result<Binding> {
    owned(root)?;
    owned(&root.join(".git"))?;
    if !root.join(".git/HEAD").symlink_metadata()?.is_file() || root.canonicalize()? != root {
        return Err(conflict());
    }
    let storage = state(root);
    owned(&storage)?;
    let p = storage.join("workspace.json");
    let metadata = p.symlink_metadata()?;
    if !metadata.is_file()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.nlink() != 1
    {
        return Err(conflict());
    }
    Binding::decode(&serde_json::from_slice(&fs::read(p)?)?)
}
fn registry_matches(row: &Registration, root: &Path, b: &Binding) -> bool {
    row.path == root
        && row.mode == b.mode
        && row.local_id == b.local_id
        && row.connection_id == b.connection_id
}
pub fn find(explicit: Option<&str>) -> Result<Option<Workspace>> {
    find_using(explicit, config)
}

pub fn find_schedule(explicit: Option<&str>) -> Result<Option<Workspace>> {
    find_using(explicit, registry::schedule_config)
}

fn find_using(
    explicit: Option<&str>,
    read_registry: fn() -> Result<Value>,
) -> Result<Option<Workspace>> {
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
    let rows = registrations(&read_registry()?)?;
    if let Some(name) = explicit {
        let target: PathBuf = std::path::absolute(name)?.components().collect();
        registration::check_redirect(&target, &dir, &rows)?;
    }
    for path in dir.ancestors() {
        let marker = path.join(META);
        let registered = rows.iter().any(|row| row.path == path);
        if marker.is_file() || marker.is_symlink() || registered {
            let b = read_binding(path).map_err(|_| conflict())?;
            if rows
                .iter()
                .filter(|row| row.path == path || row.local_id == b.local_id)
                .count()
                != 1
                || !rows.iter().any(|row| registry_matches(row, path, &b))
            {
                return Err(conflict());
            }
            return Ok(Some(Workspace {
                root: path.to_owned(),
                binding: b,
                read_registry,
            }));
        }
        if explicit.is_some() {
            return Err(not_root());
        }
    }
    Ok(None)
}
fn register(c: &mut Value, root: &Path, b: &Binding) -> Result<()> {
    let id = b.local_id.as_str();
    for row in registrations(c)? {
        if registry_matches(&row, root, b) {
            // Another team can still have a conflicting row for this ID.
            continue;
        }
        if row.path == root {
            return Err(conflict());
        }
        if row.local_id == id {
            let old = &row.path;
            if old.try_exists()? || old.is_symlink() || row.connection_id != b.connection_id {
                return Err(conflict());
            }
        }
    }
    if b.mode == "team" {
        let t = c["teams"]
            .as_object_mut()
            .and_then(|teams| {
                teams
                    .values_mut()
                    .find(|v| v["connection_id"].as_str() == b.connection_id.as_deref())
            })
            .ok_or_else(conflict)?;
        t["workspaces"][id] = json!(root);
    } else {
        c["personal"][id] = json!(root);
    }
    Ok(())
}
fn seed(root: &Path) -> Result<()> {
    template::apply(root, false)?;
    let mut args = vec!["add", "--"];
    args.extend(template::FILES.iter().map(|&(path, _)| path));
    git(root, &args)?;
    let author = match crate::runtime::git_author(root) {
        Ok(author) => author,
        // The starter files are staged so a fresh offline profile can begin
        // work and make its first commit once it has a Git identity.
        Err(error) if error.code == "GIT_AUTHOR_REQUIRED" => return Ok(()),
        Err(error) => return Err(error),
    };
    let identity = format!("{} <{}>", author.name, author.email);
    git(
        root,
        &[
            "-c",
            &format!("committer.name={}", author.name),
            "-c",
            &format!("committer.email={}", author.email),
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--author",
            &identity,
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
    let (root_guard, b) = modify_config(|c| {
        if resolve(m)? != root {
            return Err(conflict());
        }
        if let Some(row) = &replace {
            registration::remove(c, &root, row)?;
            if root.try_exists()? && fs::read_dir(&root)?.next().is_some() {
                return Err(conflict());
            }
            crate::schedule::retire(&row.local_id)?;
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
            // Git can initialize a repository with an empty template directory.
            let info = root.join(".git/info");
            fs::create_dir_all(&info)?;
            owned(&info)?;
            write(&info.join("exclude"), b"/.local/\n/repositories/\n")?;
            fs::create_dir_all(root.join(STATE))?;
            fs::set_permissions(root.join(STATE), fs::Permissions::from_mode(0o700))?;
            let mut b = json!({"local_id":Uuid::new_v4().to_string(),"mode":"personal","format":1});
            if let Some(t) = &selected {
                // Git transfers files only. Keep the same local directories on first checkout.
                for dir in template::DIRS {
                    fs::create_dir(root.join(dir))?;
                }
                b["mode"] = json!("team");
                b["connection_id"] = json!(t.connection_id);
            } else {
                seed(&root)?;
            }
            write(&root.join(META), &serde_json::to_vec_pretty(&b)?)?;
            Binding::decode(&b)?
        } else {
            let existing = read_binding(&root).map_err(|_| conflict())?;
            if selected.is_some_and(|s| Some(s.connection_id) != existing.connection_id) {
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
        read_registry: config,
    };
    let operation = w.locked()?;
    let mut result = json!({"path":root,"local_id":b.local_id,"mode":b.mode,"created":fresh});
    if b.mode == "team" {
        let t = w.team()?;
        let mut team = team::run("init", m, &root, &t, interactive)?;
        if let Some(report) = team.as_object_mut().and_then(|t| t.remove("secrets")) {
            result["secrets"] = report;
        }
        result["team"] = team;
    }
    if replace.is_some() {
        drop(operation);
        drop(root_guard);
        let _ = crate::daemon::query("reload");
    }
    Ok(result)
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn a_contended_checkout_expires_without_disturbing_the_holder() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("operation.lock");
        let held = lock(&path).unwrap();
        let error = wait_for_checkout(Duration::from_millis(60), || lock(&path)).unwrap_err();
        assert_eq!(error.code, "BUSY");
        assert_eq!(lock(&path).unwrap_err().code, "BUSY");
        drop(held);
        assert!(lock(&path).is_ok());
    }

    #[test]
    fn contention_never_retries_binding_errors_or_task_leases() {
        for code in ["WORKSPACE_CONFLICT", "SCHEDULE_BUSY", "UNSAFE_LOCK"] {
            let mut attempts = 0;
            let error = wait_for_checkout(Duration::from_secs(1), || {
                attempts += 1;
                assert_eq!(attempts, 1);
                Err(Error::new(4, code, "fixture"))
            })
            .unwrap_err();
            assert_eq!(error.code, code);
        }
    }
}
