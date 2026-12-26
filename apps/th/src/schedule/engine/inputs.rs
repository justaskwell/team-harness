//! Read a package through directory handles and fingerprint its exact execution inputs.
use super::{SKILLS, Task, read_recipe};
use crate::{Error, Result};
use rustix::fs::{self as at, Access, Dir, Mode, OFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{FileExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

pub(super) fn open(parent: &File, relative: &Path) -> io::Result<File> {
    let mut dir = parent.try_clone()?;
    for part in relative.components() {
        if part == Component::CurDir {
            continue;
        }
        let Component::Normal(name) = part else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        if name.eq_ignore_ascii_case(".git") {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW;
        dir = at::openat(&dir, name, flags, Mode::empty())?.into();
        let kind = dir.metadata()?.file_type();
        if !(kind.is_file() || kind.is_dir()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(dir)
}

pub(super) fn names(dir: &File) -> io::Result<Vec<String>> {
    let mut items = vec![];
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .to_str()
            .map_err(|_| io::ErrorKind::InvalidData)?;
        if !matches!(name, "." | "..") {
            items.push(name.to_owned());
        }
    }
    items.sort();
    Ok(items)
}

fn input_error(path: &Path) -> Error {
    Error::input(
        "SCHEDULE_INVALID_INPUT",
        "Use an existing regular file inside the task root without symbolic links",
    )
    .data(json!({"path":path}))
}

fn unavailable() -> Error {
    Error::input(
        "SCHEDULE_PROGRAM_UNAVAILABLE",
        "Install the command or select an executable available to the scheduler",
    )
}

fn text(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(|| Error::input("INVALID_PATH", "Use printable UTF-8 scheduler paths"))
}

fn execution_path() -> Result<String> {
    let home = crate::workspace::home()?;
    let home = text(&home)?;
    if home.contains(':') {
        return Err(Error::input(
            "INVALID_PATH",
            "HOME contains a PATH separator",
        ));
    }
    Ok(format!(
        "{home}/.th/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
    ))
}

fn external(root: &Path, program: &str, path: &str) -> Result<PathBuf> {
    let mut candidates = Vec::new();
    if Path::new(program).is_absolute() {
        candidates.push(PathBuf::from(program));
    } else {
        candidates.extend(
            env::split_paths(path)
                .filter(|p| p.is_absolute())
                .map(|d| d.join(program)),
        );
        if program == "th"
            && let Ok(current) = env::current_exe()
            && current.file_name().is_some_and(|s| s == "th")
        {
            candidates.push(current);
        }
    }
    candidates
        .into_iter()
        .filter_map(|p| p.canonicalize().ok())
        .find(|p| {
            p.to_str().is_some()
                && !p.starts_with(root)
                && p.is_file()
                && at::access(p, Access::EXEC_OK).is_ok()
        })
        .ok_or_else(unavailable)
}

impl Task {
    fn local_program(&self) -> bool {
        let program = &self.run[0];
        program.contains('/') && !Path::new(program).is_absolute()
    }

    pub(crate) fn script_index(&self) -> Result<Option<usize>> {
        if self.local_program() {
            return Ok(Some(0));
        }
        if !interpreted(&self.run[0]) {
            return Ok(None);
        }
        if self
            .run
            .get(1)
            .is_none_or(|s| s.is_empty() || s.starts_with('-'))
        {
            return Err(Error::input(
                "SCHEDULE_SCRIPT_REQUIRED",
                "Pass the relative script file immediately after its interpreter",
            ));
        }
        Ok(Some(1))
    }
}

fn interpreted(program: &str) -> bool {
    let name = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    matches!(
        name,
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "fish"
            | "ksh"
            | "node"
            | "nodejs"
            | "perl"
            | "lua"
            | "ruby"
            | "php"
            | "python"
            | "python3"
            | "pypy"
            | "pypy3"
            | "pwsh"
            | "bun"
            | "Rscript"
    ) || name
        .strip_prefix("python")
        .is_some_and(|s| s.starts_with(char::is_numeric))
}

// A script may also be the executable. Resolve both the loader and a bare
// interpreter named by /usr/bin/env using the same PATH as the child.
fn interpreter(file: &File, root: &Path, path: &str) -> Result<Option<PathBuf>> {
    let mut head = [0; 512];
    let len = file.read_at(&mut head, 0)?;
    let Some(line) = head[..len].strip_prefix(b"#!") else {
        if !head[..len].contains(&0) {
            return Err(Error::input(
                "SCHEDULE_SCRIPT_REQUIRED",
                "Give the executable script a shebang or name its interpreter explicitly",
            ));
        }
        return Ok(None);
    };
    let line = line.split(|&b| b == b'\n').next().unwrap_or_default();
    let mut words = std::str::from_utf8(line)
        .map_err(|_| unavailable())?
        .split_ascii_whitespace();
    let loader = words
        .next()
        .filter(|p| Path::new(p).is_absolute())
        .ok_or_else(unavailable)?;
    let mut resolved = external(root, loader, path)?;
    if loader.ends_with("/env") {
        let program = words.find(|&s| s != "-S").ok_or_else(unavailable)?;
        resolved = external(root, program, path)?;
    }
    Ok(Some(resolved))
}

type Manifest = BTreeMap<PathBuf, Value>;

fn record(file: File, name: &Path, stage: Option<&Path>, files: &mut Manifest) -> Result<()> {
    let info = file.metadata()?;
    if !info.is_file() {
        return Err(input_error(name));
    }
    let mode = info.permissions().mode() & 0o777;
    let mut copy = stage
        .map(|base| -> io::Result<File> {
            let target = base.join(name);
            if let Some(d) = target.parent() {
                fs::create_dir_all(d)?;
            }
            File::create_new(target)
        })
        .transpose()?;
    let mut hash = Sha256::new();
    let mut buf = [0; 16384];
    // A file being appended to cannot extend the review indefinitely.
    let mut file = file.take(info.len().saturating_add(1));
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        if let Some(out) = &mut copy {
            out.write_all(&buf[..n])?;
        }
    }
    if file.limit() != 1 {
        return Err(Error::new(
            4,
            "SCHEDULE_REVIEW_REQUIRED",
            "An input changed during inspection. Review a stable copy.",
        ));
    }
    if let Some(out) = copy {
        out.set_permissions(Permissions::from_mode(mode))?;
    }
    files.insert(
        name.to_owned(),
        json!({"sha256":format!("{:x}",hash.finalize()),"mode":format!("{mode:o}")}),
    );
    Ok(())
}

fn snapshot(dir: &File, prefix: &Path, stage: Option<&Path>, files: &mut Manifest) -> Result<()> {
    if prefix.components().count() > 128 {
        return Err(input_error(prefix));
    }
    for part in names(dir)? {
        let name = prefix.join(&part);
        let item = open(dir, Path::new(&part)).map_err(|_| input_error(&name))?;
        if item.metadata()?.is_dir() {
            snapshot(&item, &name, stage, files)?;
        } else {
            record(item, &name, stage, files)?;
        }
    }
    Ok(())
}

pub(super) fn plan(root: &Path, task: &Task, stage: Option<&Path>) -> Result<Value> {
    let workspace = File::open(root)?;
    let mut files = Manifest::new();
    let package = task.name.split_once('/').map(|(skill, _)| skill);
    let cwd = package.map_or_else(|| PathBuf::from("."), |name| Path::new(SKILLS).join(name));
    let base = open(&workspace, &cwd).map_err(|_| input_error(&cwd))?;
    if let Some(skill) = package {
        if let Some(stage) = stage
            && stage.canonicalize()?.starts_with(root.join(&cwd))
        {
            return Err(Error::input(
                "SCHEDULE_INVALID_INPUT",
                "Select a temporary directory outside the Skill package",
            ));
        }
        snapshot(&base, Path::new(""), stage, &mut files)?;
        let copy = stage.map(File::open).transpose()?;
        let source = read_recipe(copy.as_ref().unwrap_or(&base), skill)?;
        if !source
            .iter()
            .any(|r| r.name == task.name && r.run == task.run)
        {
            return Err(Error::new(
                4,
                "SCHEDULE_REVIEW_REQUIRED",
                "Refresh the changed task source",
            ));
        }
    }
    let path = execution_path()?;
    let program = &task.run[0];
    let local = task.local_program();
    let resolved = if local {
        PathBuf::from(program)
    } else {
        external(root, program, &path)?
    };
    let entry = task.script_index()?;
    let mut loader = None;
    if let Some(index) = entry {
        let name = Path::new(task.run[index].trim_start_matches("./"));
        let file = open(&base, name).map_err(|_| input_error(name))?;
        if !file.metadata()?.is_file() {
            return Err(input_error(name));
        }
        if local {
            if file.metadata()?.permissions().mode() & 0o100 == 0 {
                return Err(unavailable());
            }
            loader = interpreter(&file, root, &path)?;
        }
        if package.is_none() {
            record(file, name, stage, &mut files)?;
        } else if !files.contains_key(name) {
            return Err(input_error(name));
        }
    }
    let mut result = json!({"argv":task.run,"program":resolved,"cwd":cwd,"files":files,"entry":entry,"path":path,"interpreter":loader});
    result["digest"] = format!("{:x}", Sha256::digest(serde_json::to_vec(&result)?)).into();
    Ok(result)
}
