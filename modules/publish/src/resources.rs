//! Validate portable paths and the complete proposed checkout, including the
//! contents retained from the verified base. Never accept client-named blobs.
use history::{Error, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use unicode_normalization::UnicodeNormalization;

pub const SCOPE: Error = Error::new(
    403,
    "invalid_scope",
    "Select only the approved root files and skill resources.",
);
pub const STRUCTURE: Error = Error::new(
    422,
    "invalid_resource",
    "Check skill metadata, repository catalog, file modes and path collisions.",
);

fn safe(path: &str) -> bool {
    !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|s| {
            !s.is_empty()
                && s.len() <= 255
                && !s.eq_ignore_ascii_case(".git")
                && !s.ends_with([' ', '.'])
        })
        && path.len() <= 4096
        && path.split('/').count() <= 128
}

pub fn allowed(path: &str) -> bool {
    matches!(
        path,
        "AGENTS.md" | "README.md" | ".gitignore" | "repositories.yaml"
    ) || path
        .strip_prefix(".agents/skills/")
        .is_some_and(|rest| rest.contains('/') && safe(path))
}

fn slug(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.contains("--")
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn layout<'a>(paths: impl Iterator<Item = &'a String>) -> Result<()> {
    let mut spellings = BTreeMap::new();
    let mut files = BTreeSet::new();
    let mut packages = BTreeSet::new();
    for path in paths {
        if !allowed(path) {
            return Err(SCOPE);
        }
        for (idx, _) in path.match_indices('/').chain([(path.len(), "")]) {
            let item = &path[..idx];
            let key = item.nfc().collect::<String>().to_lowercase();
            if spellings.insert(key, item).is_some_and(|old| old != item) || files.contains(item) {
                return Err(STRUCTURE);
            }
        }
        files.insert(path.as_str());
        if let Some((name, _)) = path
            .strip_prefix(".agents/skills/")
            .and_then(|s| s.split_once('/'))
        {
            packages.insert(name);
        }
    }
    for name in packages {
        if !slug(name) || !files.contains(format!(".agents/skills/{name}/SKILL.md").as_str()) {
            return Err(STRUCTURE);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Skill {
    name: String,
    description: String,
}

fn check_skill(name: &str, bytes: &[u8]) -> Result<()> {
    let data = std::str::from_utf8(bytes).map_err(|_| STRUCTURE)?;
    let mut lines = data.lines();
    if lines.next() != Some("---") {
        return Err(STRUCTURE);
    }
    let mut front = String::new();
    for line in lines {
        if line == "---" {
            let skill: Skill = serde_yaml_ng::from_str(&front).map_err(|_| STRUCTURE)?;
            return if skill.name == name
                && !skill.description.trim().is_empty()
                && skill.description.chars().count() <= 1024
            {
                Ok(())
            } else {
                Err(STRUCTURE)
            };
        }
        front.push_str(line);
        front.push('\n');
    }
    Err(STRUCTURE)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    repositories: Vec<Entry>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: u64,
    name: String,
    description: String,
    url: String,
}

fn check_catalog(bytes: &[u8]) -> Result<()> {
    let catalog: Catalog = serde_yaml_ng::from_slice(bytes).map_err(|_| STRUCTURE)?;
    if catalog.version != 1 {
        return Err(STRUCTURE);
    }
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    for entry in catalog.repositories {
        if entry.name.split('/').count() != 2
            || !safe(&entry.name)
            || !entry
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'/' | b'-' | b'_'))
            || entry.id == 0
            || !ids.insert(entry.id)
            || !names.insert(entry.name.to_lowercase())
            || entry.description.trim().is_empty()
            || entry.url != format!("https://github.com/{}.git", entry.name)
        {
            return Err(STRUCTURE);
        }
    }
    Ok(())
}

pub fn check_data(path: &str, bytes: &[u8]) -> Result<()> {
    if path == "repositories.yaml" {
        return check_catalog(bytes);
    }
    if let Some((name, "SKILL.md")) = path
        .strip_prefix(".agents/skills/")
        .and_then(|s| s.split_once('/'))
    {
        return check_skill(name, bytes);
    }
    Ok(())
}
