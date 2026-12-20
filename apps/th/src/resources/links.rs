use crate::{Error, Result, workspace};
use clap::ArgMatches;
use rustix::fs::{self as at, AtFlags, Mode, OFlags, RenameFlags};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

const SKILLS: &str = ".agents/skills";

pub(crate) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn invalid(name: &str) -> Error {
    Error::input(
        "INVALID_SKILL",
        "Choose a workspace Skill with a valid directory name, matching SKILL.md and regular files",
    )
    .data(json!({"name":name}))
}

// A global link exposes the whole package, not just its entry point.
fn regular_tree(source: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if !(kind.is_file() || kind.is_dir() && regular_tree(&entry.path())?) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn check_source(source: &Path, name: &str) -> Result<()> {
    if !valid_name(name)
        || source.file_name().and_then(|n| n.to_str()) != Some(name)
        || source.canonicalize().as_deref().ok() != Some(source)
        || !regular_tree(source).unwrap_or(false)
        || super::meta(&source.join("SKILL.md")).is_none_or(|(n, _)| n != name)
    {
        return Err(invalid(name));
    }
    Ok(())
}

fn conflict() -> Error {
    Error::new(
        4,
        "SKILL_CONFLICT",
        "Check the user entry and workspace source with th skill list before retrying",
    )
}

fn check_parents(base: &Path) -> Result<()> {
    for path in [base.join(".agents"), base.join(SKILLS)] {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(conflict().data(json!({"path":path}))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

// Resolve direct relative links without treating another link to the same
// directory as one owned by this workspace. This also works after removal.
pub(super) fn destination(target: &Path, link: &Path) -> PathBuf {
    let mut parent = target.parent().unwrap();
    let mut rest = link;
    while let Ok(suffix) = rest.strip_prefix("..") {
        parent = parent.parent().unwrap_or(parent);
        rest = suffix;
    }
    parent.join(rest)
}

fn real_directory(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
}

fn available(sources: &Path, targets: &Path, install: bool) -> Result<BTreeSet<String>> {
    let dir = if install { sources } else { targets };
    let mut names = BTreeSet::new();
    if !dir.try_exists()? {
        return Ok(names);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if install {
            if kind.is_dir() || kind.is_symlink() {
                names.insert(name);
            }
        } else if kind.is_symlink()
            && valid_name(&name)
            && name != "th"
            && destination(&entry.path(), &fs::read_link(entry.path())?) == sources.join(&name)
        {
            names.insert(name);
        }
    }
    Ok(names)
}

fn required() -> Error {
    Error::input(
        "SKILL_SELECTION_REQUIRED",
        "Select Skill names or pass --all",
    )
}

fn choose(names: BTreeSet<String>) -> Result<BTreeSet<String>> {
    if names.is_empty() {
        return Ok(names);
    }
    let choices: Vec<_> = names.into_iter().collect();
    for (i, name) in choices.iter().enumerate() {
        eprintln!("{} [ ] {}", i + 1, name.escape_default());
    }
    eprint!("Select numbers separated by spaces, 'all', or Enter to cancel: ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    match line.trim() {
        "" => Err(required()),
        "all" => Ok(choices.into_iter().collect()),
        text => text
            .replace(',', " ")
            .split_whitespace()
            .map(|number| {
                number
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| choices.get(i))
                    .cloned()
                    .ok_or_else(required)
            })
            .collect(),
    }
}

struct Plan {
    name: String,
    source: PathBuf,
    target: PathBuf,
    current: Option<PathBuf>,
    link: Option<PathBuf>,
    action: &'static str,
}

impl Plan {
    fn inspect(
        name: String,
        sources: &Path,
        targets: &Path,
        install: bool,
        replace: Option<&Path>,
    ) -> Result<Self> {
        if !valid_name(&name) {
            return Err(invalid(&name));
        }
        let source = sources.join(&name);
        let target = targets.join(&name);
        if install {
            check_source(&source, &name)?;
        }
        let (link, current) = match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_symlink() => {
                let raw = fs::read_link(&target)?;
                let old = destination(&target, &raw);
                (Some(raw), Some(old))
            }
            Ok(_) => (None, Some(target.clone())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (None, None),
            Err(e) => return Err(e.into()),
        };
        let owned = link.is_some() && current.as_ref() == Some(&source);
        let action = match (install, current.as_deref()) {
            _ if name == "th" || target == source => "conflict",
            (false, None) => "unchanged",
            (true, _) if owned => "unchanged",
            (false, _) if owned => "uninstall",
            (true, None) if replace.is_none() => "install",
            (true, Some(old)) if link.is_some() && replace == Some(old) && real_directory(old) => {
                "replace"
            }
            _ => "conflict",
        };
        Ok(Self {
            name,
            source,
            target,
            current,
            link,
            action,
        })
    }

    fn report(&self) -> Value {
        let mut row = json!({
            "name":self.name,"source":self.source,"target":self.target,
            "current_source":self.current.as_deref().map(Path::to_string_lossy),
            "action":self.action
        });
        if let Some(old) = &self.current
            && matches!(self.action, "conflict" | "replace")
        {
            row["comparison"] = super::compare_sources(old, &self.source);
        }
        row
    }

    fn apply(&self, dir: &File) -> io::Result<()> {
        let entry = self.name.as_str();
        let Some(expected) = &self.link else {
            return Ok(at::symlinkat(&self.source, dir, entry)?);
        };
        let matches = |name: &str| {
            at::readlinkat(dir, name, Vec::new())
                .is_ok_and(|s| s.as_bytes() == expected.as_os_str().as_bytes())
        };
        let replace = self.action == "replace";
        if !matches(entry) || replace && !self.current.as_deref().is_some_and(real_directory) {
            return Err(io::Error::other("The user link changed"));
        }
        // Move first, then verify what actually moved. Never unlink a file
        // or a different link raced into place by a separate installer.
        let exchange_name = format!(".th-link-{}", uuid::Uuid::new_v4());
        let tmp = exchange_name.as_str();
        let flags = if replace {
            at::symlinkat(&self.source, dir, tmp)?;
            RenameFlags::EXCHANGE
        } else {
            RenameFlags::NOREPLACE
        };
        if let Err(e) = at::renameat_with(dir, entry, dir, tmp, flags) {
            if replace {
                at::unlinkat(dir, tmp, AtFlags::empty())?;
            }
            return Err(e.into());
        }
        if !matches(tmp) {
            at::renameat_with(dir, tmp, dir, entry, flags).map_err(|_| {
                io::Error::other(format!(
                    "The user entry changed. Inspect {tmp} before retrying"
                ))
            })?;
            if replace {
                at::unlinkat(dir, tmp, AtFlags::empty())?;
            }
            return Err(io::Error::other("The user entry changed"));
        }
        Ok(at::unlinkat(dir, tmp, AtFlags::empty())?)
    }
}

// Pin both parent directories for all mutations. A redirected path between
// preview and execution must never make us write through a symlink.
fn open_targets(home: &File, create: bool) -> io::Result<File> {
    let mut dir = home.try_clone()?;
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for name in [".agents", "skills"] {
        if create {
            match at::mkdirat(&dir, name, Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                Err(e) => return Err(e.into()),
            }
        }
        dir = at::openat(&dir, name, flags, Mode::empty())?.into();
    }
    Ok(dir)
}

fn selection(
    m: &ArgMatches,
    sources: &Path,
    targets: &Path,
    install: bool,
    interactive: bool,
) -> Result<BTreeSet<String>> {
    if let Some(names) = m.get_many::<String>("names") {
        return Ok(names.cloned().collect());
    }
    if m.get_flag("all") {
        return available(sources, targets, install);
    }
    if interactive && install {
        return choose(available(sources, targets, true)?);
    }
    Err(required())
}

pub fn run(op: &str, m: &ArgMatches, root: &Path, interactive: bool) -> Result<Value> {
    let install = op == "skill.install";
    let dry_run = m.get_flag("dry-run");
    let replace = if install {
        m.get_one::<String>("replace-from").map(Path::new)
    } else {
        None
    };
    if replace.is_some_and(|p| !p.is_absolute() || p.iter().any(|part| part == ".."))
        || replace.is_some()
            && m.get_many::<String>("names")
                .is_none_or(|names| names.len() != 1)
    {
        return Err(Error::input(
            "INVALID_SKILL_SELECTION",
            "Use --replace-from with one explicit name and the absolute previous source directory",
        ));
    }
    let home = workspace::home()?.canonicalize()?;
    let sources = root.join(SKILLS);
    let targets = home.join(SKILLS);
    check_parents(root)?;
    check_parents(&home)?;
    let names = selection(m, &sources, &targets, install, interactive)?;

    // Separate workspaces share this user directory. Acquire after prompts,
    // without creating a lock file in a discovery directory or on a dry run.
    let guard = File::open(&home)?;
    guard.try_lock().map_err(|_| {
        Error::new(
            4,
            "BUSY",
            "Another process is changing user Skills. Check status and retry.",
        )
    })?;
    check_parents(root)?;
    check_parents(&home)?;
    let plans = names
        .into_iter()
        .map(|name| Plan::inspect(name, &sources, &targets, install, replace))
        .collect::<Result<Vec<_>>>()?;
    let items: Vec<_> = plans.iter().map(Plan::report).collect();
    let mut data = json!({"items":items,"dry_run":dry_run,"changed":0});
    if plans.iter().any(|p| p.action == "conflict") {
        return Err(conflict().data(data));
    }
    if dry_run || plans.iter().all(|p| p.action == "unchanged") {
        return Ok(data);
    }
    let dir = open_targets(&guard, install)?;
    let mut changed = 0;
    for (i, plan) in plans.iter().enumerate() {
        if plan.action == "unchanged" {
            continue;
        }
        let result = if install {
            check_source(&plan.source, &plan.name)
        } else {
            Ok(())
        }
        .and_then(|()| plan.apply(&dir).map_err(Error::from));
        if let Err(error) = result {
            data["failed"] = json!(plan.name);
            return Err(Error::new(
                if changed == 0 { 4 } else { 6 },
                "SKILL_LINK_FAILED",
                format!("{}. Recheck Skill links before retrying", error.message),
            )
            .data(data));
        }
        data["items"][i]["changed"] = json!(true);
        changed += 1;
        data["changed"] = json!(changed);
    }
    Ok(data)
}
