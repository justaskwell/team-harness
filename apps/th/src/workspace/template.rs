//! Compile a fixed set of reviewed files into the client. Never copy local example edits at runtime.
use super::{check_directory, exclusive, owned, resolve};
use crate::{Error, Result};
use clap::ArgMatches;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    path::Path,
};

macro_rules! asset {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("../../../../examples/workspace/", $name)),
        )
    };
}

pub(super) const FILES: &[(&str, &str)] = &[
    asset!(".gitignore"),
    asset!("AGENTS.md"),
    asset!("README.md"),
    asset!("repositories.yaml"),
    asset!(".agents/skills/check-release-notes/SKILL.md"),
    asset!(".agents/skills/check-release-notes/check.py"),
    asset!(".agents/skills/check-release-notes/example.md"),
];
pub(super) const DIRS: &[&str] = &["docs", "repositories", ".agents", ".agents/skills"];

pub fn seed(m: &ArgMatches) -> Result<Value> {
    let root = resolve(m)?;
    fs::create_dir_all(&root)?;
    owned(&root)?;
    let guard = exclusive(File::open(&root)?)?;
    check_directory(&root, &guard)?;
    if fs::read_dir(&root)?.next().is_some() {
        return Err(Error::new(
            4,
            "SEED_NOT_EMPTY",
            "Choose a new or empty seed directory.",
        ));
    }
    apply(&root, false)
}

pub fn apply(root: &Path, dry: bool) -> Result<Value> {
    let dirs = DIRS
        .iter()
        .copied()
        .chain([".agents/skills/check-release-notes"]);
    let mut missing = Vec::new();
    let mut preserved = Vec::new();
    // Check parents first so a link or a file in place of a directory stops the whole plan.
    for (name, content) in dirs
        .map(|d| (d, None))
        .chain(FILES.iter().map(|&(name, text)| (name, Some(text))))
    {
        let path = root.join(name);
        match path.symlink_metadata() {
            Ok(meta) if content.is_none() && meta.is_dir() => owned(&path)?,
            Ok(meta) if content.is_some() && meta.is_file() => preserved.push(name),
            Ok(_) => {
                return Err(Error::new(
                    4,
                    "TEMPLATE_CONFLICT",
                    format!("Check the type or symbolic link at {name}."),
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => missing.push((name, content)),
            Err(e) => return Err(e.into()),
        }
    }
    let mut result = json!({"path":root,"template":"workspace","dry_run":dry,"created":[],"would_create":[],"preserved":preserved});
    let mut paths = Vec::new();
    for (name, content) in missing {
        if !dry {
            let path = root.join(name);
            if let Some(text) = content {
                let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
                tmp.write_all(text.as_bytes())?;
                tmp.persist_noclobber(path).map_err(|e| e.error)?;
            } else {
                fs::create_dir(path)?;
            }
        }
        paths.push(name);
    }
    result[if dry { "would_create" } else { "created" }] = json!(paths);
    Ok(result)
}
