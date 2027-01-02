//! Native history stays in Desktop's store. The caller holds the handoff lock,
//! checks both writers, the account and environment, and verifies file contents.
use crate::{Error, Result};
use nix::unistd::Uid;
use rustix::{
    fs::{self as at, AtFlags, Dir, FileType, Mode, OFlags, Stat},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Identity {
    device: at::Dev,
    inode: u64,
}

impl From<&Stat> for Identity {
    fn from(stat: &Stat) -> Self {
        Self {
            device: stat.st_dev,
            inode: stat.st_ino,
        }
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Profile {
    root: PathBuf,
    directory: Identity,
    projects: Identity,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Roots {
    profile: Profile,
    desktop: Profile,
    project: PathBuf,
    directory: Identity,
}

// Inodes may be reused after unlink. Pin the link's change time as well.
// Directory times cannot be pinned because Claude adds entries to them.
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Link {
    identity: Identity,
    changed: i64,
    nanos: u32,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Route {
    roots: Roots,
    folder: Identity,
    link: Option<Link>,
}

fn invalid() -> Error {
    Error::new(
        4,
        "CLAUDE_HISTORY_UNVERIFIED",
        "Check the selected project, native history directories and permissions before continuing.",
    )
}

fn collision() -> Error {
    Error::new(
        4,
        "CLAUDE_HISTORY_CONFLICT",
        "Inspect both project entries. Preparation requires a new project with no existing history.",
    )
}

pub(super) fn slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn literal(path: &Path) -> Result<()> {
    if path.canonicalize().map_err(|_| invalid())?.as_os_str() != path.as_os_str() {
        return Err(invalid());
    }
    Ok(())
}

fn directory(parent: &File, name: &Path) -> Result<File> {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    at::openat(parent, name, flags, Mode::empty())
        .map(File::from)
        .map_err(|_| invalid())
}

fn owned(dir: &File, private: bool) -> Result<Identity> {
    let stat = at::fstat(dir).map_err(|_| invalid())?;
    if stat.st_uid != Uid::effective().as_raw()
        || stat.st_mode & 0o022 != 0
        || stat.st_mode & 0o500 != 0o500
        || private && stat.st_mode & 0o777 != 0o700
    {
        return Err(invalid());
    }
    Ok(Identity::from(&stat))
}

// Pin each ancestor before inspecting a child. Reject even alternate spellings
// of the same path since Claude derives the store name from the literal cwd.
fn root(path: &Path, private: bool) -> Result<(File, Identity)> {
    if !path.is_absolute()
        || path
            .to_str()
            .is_none_or(|s| s.chars().any(char::is_control))
    {
        return Err(invalid());
    }
    let mut dir = File::open("/").map_err(|_| invalid())?;
    for part in path.components().skip(1) {
        let Component::Normal(name) = part else {
            return Err(invalid());
        };
        dir = directory(&dir, Path::new(name))?;
    }
    literal(path)?;
    let id = owned(&dir, private)?;
    Ok((dir, id))
}

fn store(path: &Path, isolated: bool) -> Result<(File, Profile)> {
    let (dir, identity) = root(path, isolated)?;
    let projects = directory(&dir, Path::new("projects"))?;
    literal(&path.join("projects"))?;
    let profile = Profile {
        root: path.to_owned(),
        directory: identity,
        projects: owned(&projects, true)?,
    };
    Ok((projects, profile))
}

struct Layout {
    roots: Roots,
    cli: File,
    native: File,
    name: String,
    target: PathBuf,
}

impl Layout {
    fn open(profile: &Path, desktop: &Path, project: &Path, scoped: bool) -> Result<Self> {
        let overlaps = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
        let cwd = project.to_str().ok_or_else(invalid)?;
        if !cwd.is_ascii()
            || cwd.len() > 120
            || overlaps(project, desktop)
            || overlaps(project, profile)
            || scoped && overlaps(profile, desktop)
            || !scoped && profile.as_os_str() != desktop.as_os_str()
        {
            return Err(invalid());
        }
        let (_, directory) = root(project, scoped)?;
        let (native, desktop_store) = store(desktop, false)?;
        let (cli, cli_store) = if scoped {
            store(profile, true)?
        } else {
            (
                native.try_clone().map_err(|_| invalid())?,
                desktop_store.clone(),
            )
        };
        if scoped
            && (cli_store.directory == desktop_store.directory
                || cli_store.projects == desktop_store.projects)
        {
            return Err(invalid());
        }
        if [&cli_store, &desktop_store]
            .iter()
            .any(|store| store.directory == directory || store.projects == directory)
        {
            return Err(invalid());
        }
        let name = slug(cwd);
        Ok(Self {
            roots: Roots {
                profile: cli_store,
                desktop: desktop_store,
                project: project.to_owned(),
                directory,
            },
            cli,
            native,
            target: desktop.join("projects").join(&name),
            name,
        })
    }

    fn folder(&self, scoped: bool) -> Result<(File, Identity)> {
        let folder = directory(&self.native, Path::new(&self.name))?;
        literal(&self.target)?;
        let id = owned(&folder, scoped)?;
        Ok((folder, id))
    }

    fn absent(&self, store: &File) -> bool {
        matches!(
            at::statat(store, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW),
            Err(Errno::NOENT)
        )
    }

    fn link(&self) -> Result<Link> {
        let name = self.name.as_str();
        let text = at::readlinkat(&self.cli, name, Vec::new()).map_err(|_| invalid())?;
        let stat = at::statat(&self.cli, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| invalid())?;
        if text.to_bytes() != self.target.as_os_str().as_bytes()
            || FileType::from_raw_mode(stat.st_mode) != FileType::Symlink
            || stat.st_uid != Uid::effective().as_raw()
            || stat.st_nlink != 1
        {
            return Err(invalid());
        }
        Ok(Link {
            identity: Identity::from(&stat),
            changed: stat.st_ctime,
            nanos: u32::try_from(stat.st_ctime_nsec).map_err(|_| invalid())?,
        })
    }
}

// The dedicated project may gain Claude's own memory and session directories
// after its first turn. Never enumerate neighboring history in direct mode.
fn dedicated(folder: &File, session: Option<&str>) -> Result<()> {
    for entry in Dir::read_from(folder).map_err(|_| invalid())? {
        let entry = entry.map_err(|_| invalid())?;
        let name = entry.file_name().to_str().map_err(|_| invalid())?;
        if matches!(name, "." | "..") {
            continue;
        }
        let session = session.ok_or_else(collision)?;
        if name == "memory" || name == session {
            owned(&directory(folder, Path::new(name))?, false)?;
        } else if name.strip_suffix(".jsonl") != Some(session) {
            return Err(collision());
        }
    }
    Ok(())
}

/// The normal route only inspects existing directories.
pub(super) fn direct(desktop: &Path, project: &Path) -> Result<Route> {
    let layout = Layout::open(desktop, desktop, project, false)?;
    let (_, folder) = layout.folder(false)?;
    Ok(Route {
        roots: layout.roots,
        folder,
        link: None,
    })
}

/// Pin the new empty folder. Persist this reservation before sharing it.
pub(super) fn reserve(profile: &Path, desktop: &Path, project: &Path) -> Result<Route> {
    let layout = Layout::open(profile, desktop, project, true)?;
    if !layout.absent(&layout.cli) || !layout.absent(&layout.native) {
        return Err(collision());
    }
    at::mkdirat(&layout.native, layout.name.as_str(), Mode::RWXU).map_err(|_| collision())?;
    let (dir, folder) = layout.folder(true)?;
    dedicated(&dir, None)?;
    Ok(Route {
        roots: layout.roots,
        folder,
        link: None,
    })
}

#[cfg(test)]
fn prepare(profile: &Path, desktop: &Path, project: &Path) -> Result<Route> {
    let mut route = reserve(profile, desktop, project)?;
    route.connect(profile, desktop, project)?;
    Ok(route)
}

pub(super) fn incomplete() -> Error {
    Error::new(
        4,
        "CLAUDE_HANDOFF_INCOMPLETE",
        "Preserve both project entries. Check the original profile and project. Resume --prepare only if the reserved Desktop folder is empty and the CLI link is absent. Never replace an unverified entry.",
    )
}
impl Route {
    pub(super) fn pending(&self) -> bool {
        self.link.is_none() && self.roots.profile != self.roots.desktop
    }
    pub(super) fn connect(&mut self, profile: &Path, desktop: &Path, project: &Path) -> Result<()> {
        let layout = Layout::open(profile, desktop, project, true)?;
        if !self.pending() || layout.roots != self.roots || !layout.absent(&layout.cli) {
            return Err(incomplete());
        }
        let (dir, id) = layout.folder(true)?;
        if id != self.folder {
            return Err(incomplete());
        }
        dedicated(&dir, None)?;
        at::symlinkat(&layout.target, &layout.cli, layout.name.as_str())
            .map_err(|_| incomplete())?;
        let link = layout.link().map_err(|_| incomplete())?;
        let current = Layout::open(profile, desktop, project, true)?;
        if current.roots != self.roots
            || current.folder(true)?.1 != self.folder
            || current.link()? != link
        {
            return Err(incomplete());
        }
        self.link = Some(link);
        Ok(())
    }

    fn verified(
        &self,
        profile: &Path,
        desktop: &Path,
        project: &Path,
        session: &str,
    ) -> Result<Layout> {
        if !th_mailbox::valid_id(session) {
            return Err(invalid());
        }
        if self.pending() {
            return Err(incomplete());
        }
        let scoped = self.link.is_some();
        let layout = Layout::open(profile, desktop, project, scoped)?;
        if layout.roots != self.roots {
            return Err(invalid());
        }
        let (folder, id) = layout.folder(scoped)?;
        if id != self.folder {
            return Err(invalid());
        }
        if scoped {
            dedicated(&folder, Some(session))?;
        }
        match at::statat(
            &folder,
            format!("{session}.jsonl"),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Err(Errno::NOENT) => (),
            Ok(stat)
                if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
                    && stat.st_uid == Uid::effective().as_raw()
                    && stat.st_mode & 0o777 == 0o600
                    && stat.st_nlink == 1 => {}
            _ => return Err(invalid()),
        }
        if let Some(link) = &self.link
            && &layout.link()? != link
        {
            return Err(invalid());
        }
        Ok(layout)
    }

    pub(super) fn check(
        &self,
        profile: &Path,
        desktop: &Path,
        project: &Path,
        session: &str,
    ) -> Result<PathBuf> {
        let layout = self.verified(profile, desktop, project, session)?;
        Ok(layout.target.join(format!("{session}.jsonl")))
    }

    pub(super) fn release(
        &self,
        profile: &Path,
        desktop: &Path,
        project: &Path,
        session: &str,
    ) -> Result<()> {
        if self.link.is_none() {
            return Err(invalid());
        }
        let layout = self.verified(profile, desktop, project, session)?;
        at::unlinkat(&layout.cli, layout.name.as_str(), AtFlags::empty()).map_err(|_| invalid())?;
        if !layout.absent(&layout.cli) {
            return Err(invalid());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, Permissions},
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };

    const SESSION: &str = "00000000-0000-4000-8000-000000000004";
    const OTHER: &str = "00000000-0000-4000-8000-000000000005";

    struct Fixture {
        _tmp: tempfile::TempDir,
        cli: PathBuf,
        desktop: PathBuf,
        project: PathBuf,
        target: PathBuf,
        link: PathBuf,
    }

    fn mode(path: &Path, permissions: u32) {
        fs::set_permissions(path, Permissions::from_mode(permissions)).unwrap();
    }

    fn create(path: &Path) {
        fs::create_dir(path).unwrap();
        mode(path, 0o700);
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let cli = root.join("isolated");
            let desktop = root.join("native");
            let project = root.join("demo.one");
            for path in [
                &cli,
                &desktop,
                &cli.join("projects"),
                &desktop.join("projects"),
                &project,
            ] {
                create(path);
            }
            mode(&desktop, 0o755);
            let name = project
                .to_str()
                .unwrap()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
            assert!(name.ends_with("-demo-one"));
            Self {
                _tmp: tmp,
                link: cli.join("projects").join(&name),
                target: desktop.join("projects").join(&name),
                cli,
                desktop,
                project,
            }
        }

        fn prepare(&self) -> Result<Route> {
            prepare(&self.cli, &self.desktop, &self.project)
        }

        fn check(&self, route: &Route) -> Result<PathBuf> {
            route.check(&self.cli, &self.desktop, &self.project, SESSION)
        }

        fn release(&self, route: &Route) -> Result<()> {
            route.release(&self.cli, &self.desktop, &self.project, SESSION)
        }
    }

    #[test]
    fn an_interrupted_reservation_grants_no_access_and_never_adopts_an_unknown_link() {
        let f = Fixture::new();
        let reserved = reserve(&f.cli, &f.desktop, &f.project).unwrap();
        assert!(reserved.pending() && !f.link.exists() && f.target.is_dir());
        assert!(f.check(&reserved).is_err());
        let mut recovered: Route =
            serde_json::from_slice(&serde_json::to_vec(&reserved).unwrap()).unwrap();
        recovered.connect(&f.cli, &f.desktop, &f.project).unwrap();
        f.check(&recovered).unwrap();
        // A crash after link creation but before the final save cannot
        // authorize taking ownership of a link with no recorded identity.
        let mut pending = reserved;
        assert!(pending.connect(&f.cli, &f.desktop, &f.project).is_err());
        assert!(f.release(&pending).is_err());
        assert!(f.link.is_symlink());
        f.release(&recovered).unwrap();
        fs::write(f.target.join("unexpected"), "new work").unwrap();
        assert!(pending.connect(&f.cli, &f.desktop, &f.project).is_err());
        assert!(!f.link.exists());
    }

    #[test]
    fn one_native_file_survives_release_and_other_projects_stay_private() {
        let f = Fixture::new();
        let private = f.cli.join("settings.json");
        fs::write(&private, "local").unwrap();
        let other = f.desktop.join("projects/other");
        create(&other);
        let route = f.prepare().unwrap();
        let path = f.check(&route).unwrap();
        assert_eq!(path, f.target.join(format!("{SESSION}.jsonl")));
        assert_eq!(fs::read_link(&f.link).unwrap(), f.target);
        assert!(!path.exists());
        let alias = f.link.join(format!("{SESSION}.jsonl"));
        fs::write(&alias, "one\n").unwrap();
        mode(&path, 0o600);
        assert_eq!(
            path.metadata().unwrap().ino(),
            alias.metadata().unwrap().ino()
        );
        create(&f.target.join("memory"));
        create(&f.target.join(SESSION));
        let mut saved = serde_json::to_value(&route).unwrap();
        let restored: Route = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(restored, route);
        saved["unexpected"] = true.into();
        assert!(serde_json::from_value::<Route>(saved).is_err());
        assert_eq!(f.check(&restored).unwrap(), path);
        f.release(&restored).unwrap();
        assert!(f.link.symlink_metadata().is_err());
        assert!(f.release(&restored).is_err());
        assert!(f.prepare().is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "one\n");
        assert_eq!(fs::read_to_string(private).unwrap(), "local");
        assert!(other.is_dir());
    }

    #[test]
    fn direct_requires_the_same_existing_store_and_only_checks_the_selected_file() {
        let f = Fixture::new();
        mode(&f.project, 0o755);
        let open = || direct(&f.desktop, &f.project);
        assert!(open().is_err());
        assert!(!f.target.exists());
        create(&f.target);
        mode(&f.target, 0o755);
        let route = open().unwrap();
        let path = f.target.join(format!("{SESSION}.jsonl"));
        fs::write(&path, "native").unwrap();
        mode(&path, 0o600);
        symlink("absent", f.target.join(format!("{OTHER}.jsonl"))).unwrap();
        let check = || route.check(&f.desktop, &f.desktop, &f.project, SESSION);
        assert_eq!(check().unwrap(), path);
        assert!(
            route
                .release(&f.desktop, &f.desktop, &f.project, SESSION)
                .is_err()
        );
        assert!(f.check(&route).is_err());
        mode(&f.project, 0o775);
        assert!(check().is_err());
        mode(&f.project, 0o755);
        mode(&f.target, 0o757);
        assert!(check().is_err());
        mode(&f.target, 0o755);
        mode(&f.desktop.join("projects"), 0o755);
        assert!(check().is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "native");
    }

    #[test]
    fn refuse_both_collisions_including_dangling_links_and_slug_aliases() {
        let f = Fixture::new();
        symlink("absent", &f.link).unwrap();
        assert!(f.prepare().is_err());
        assert!(!f.target.exists());
        assert!(f.link.is_symlink());
        let f = Fixture::new();
        create(&f.target);
        assert!(f.prepare().is_err());
        assert!(!f.link.is_symlink());
        let f = Fixture::new();
        let route = f.prepare().unwrap();
        let alias = f.project.with_file_name("demo-one");
        create(&alias);
        assert!(prepare(&f.cli, &f.desktop, &alias).is_err());
        assert!(route.release(&f.cli, &f.desktop, &alias, SESSION).is_err());
        assert!(f.link.is_symlink());
    }

    #[test]
    fn refuse_overlaps_long_or_non_ascii_paths_and_redirected_ancestors() {
        let f = Fixture::new();
        let nested = f.cli.join("nested");
        create(&nested);
        create(&nested.join("projects"));
        assert!(prepare(&f.cli, &f.cli, &f.project).is_err());
        assert!(prepare(&f.cli, &nested, &f.project).is_err());
        assert!(prepare(&f.cli, &f.desktop, &nested).is_err());
        let alias = f.project.with_file_name("alias");
        symlink(&f.cli, &alias).unwrap();
        assert!(prepare(&alias.join("nested"), &f.desktop, &f.project).is_err());
        for name in ["é", &"q".repeat(121)] {
            let project = f.project.with_file_name(name);
            create(&project);
            assert!(prepare(&f.cli, &f.desktop, &project).is_err());
        }
        mode(&f.project, 0o755);
        assert!(f.prepare().is_err());
        assert!(!f.target.exists());
        assert!(!f.link.is_symlink());
    }

    #[test]
    fn refuse_replaced_link_even_with_identical_destination() {
        let f = Fixture::new();
        let route = f.prepare().unwrap();
        fs::rename(&f.link, f.cli.join("old")).unwrap();
        symlink(&f.target, &f.link).unwrap();
        assert!(f.check(&route).is_err());
        assert!(f.release(&route).is_err());
        assert!(f.link.is_symlink());
    }

    #[test]
    fn pin_the_source_folder_and_both_profile_roots_and_stores() {
        let locations: [fn(&Fixture) -> PathBuf; 6] = [
            |f| f.project.clone(),
            |f| f.target.clone(),
            |f| f.desktop.join("projects"),
            |f| f.cli.join("projects"),
            |f| f.cli.clone(),
            |f| f.desktop.clone(),
        ];
        for location in locations {
            let f = Fixture::new();
            let route = f.prepare().unwrap();
            let path = &location(&f);
            let backup = path.with_file_name("saved");
            fs::rename(path, &backup).unwrap();
            create(path);
            // Move the original children back to isolate the changed parent.
            for item in fs::read_dir(&backup).unwrap() {
                let item = item.unwrap();
                fs::rename(item.path(), path.join(item.file_name())).unwrap();
            }
            assert!(f.check(&route).is_err());
            assert!(f.release(&route).is_err());
            assert!(f.link.is_symlink());
        }
    }

    #[test]
    fn refuse_unrelated_sessions_unsafe_files_and_linked_memory() {
        let f = Fixture::new();
        let route = f.prepare().unwrap();
        assert!(
            route
                .check(&f.cli, &f.desktop, &f.project, "../other")
                .is_err()
        );
        let path = f.check(&route).unwrap();
        fs::write(&path, "one").unwrap();
        mode(&path, 0o644);
        assert!(f.check(&route).is_err());
        mode(&path, 0o600);
        assert!(route.check(&f.cli, &f.desktop, &f.project, OTHER).is_err());
        fs::hard_link(&path, f.cli.join("copy")).unwrap();
        assert!(f.release(&route).is_err());
        fs::rename(&path, f.cli.join("original")).unwrap();
        symlink(f.cli.join("original"), &path).unwrap();
        assert!(f.check(&route).is_err());
        fs::rename(&path, f.cli.join("saved")).unwrap();
        symlink(&f.project, f.target.join("memory")).unwrap();
        assert!(f.release(&route).is_err());
        assert!(f.link.is_symlink());
    }
}
