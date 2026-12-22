//! Portable, I/O-free publication rules for the native CLI and Wasm service.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GitAuthor {
    pub name: String,
    pub email: String,
}

impl GitAuthor {
    #[must_use]
    pub fn valid(&self) -> bool {
        [&self.name, &self.email].into_iter().all(|part| {
            !part.is_empty()
                && part.trim() == part
                && !part.contains(['<', '>'])
                && !part.chars().any(char::is_control)
        })
    }
}

#[must_use]
pub fn valid_message(message: &str) -> bool {
    valid_author_message(message) && !has_trailer(message, "Team-Account-ID")
}

#[must_use]
pub fn valid_author_message(message: &str) -> bool {
    valid_legacy_message(message) && !has_trailer(message, "Team-Account")
}

fn has_trailer(message: &str, name: &str) -> bool {
    message.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case(name))
    })
}

#[must_use]
pub fn valid_team_account_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
}

#[must_use]
pub fn team_account_trailers(display_name: &str, account_id: &str) -> String {
    format!("Team-Account: {display_name}\nTeam-Account-ID: {account_id}")
}

#[must_use]
pub fn valid_legacy_message(message: &str) -> bool {
    !message.is_empty()
        && message.trim() == message
        && message.len() <= 8192
        && !message
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        && !message.lines().any(|line| {
            line.trim_start()
                .to_ascii_lowercase()
                .starts_with("team-harness-")
        })
}

#[must_use]
pub fn valid_mode(mode: &str) -> bool {
    matches!(mode, "100644" | "100755")
}

#[must_use]
pub fn safe(path: &str) -> bool {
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

const ROOT_FILES: [&str; 4] = ["AGENTS.md", "README.md", ".gitignore", "repositories.yaml"];

pub fn default_paths() -> impl Iterator<Item = &'static str> {
    ROOT_FILES.into_iter().chain(["docs", ".agents/skills"])
}

/// A selector can also name a directory that has a fixed role in the template.
#[must_use]
pub fn selectable(path: &str) -> bool {
    allowed(path)
        || matches!(path, "docs" | ".agents" | ".agents/skills")
        || (path.starts_with(".agents/skills/") && safe(path))
}

/// Shared trees can contain ordinary workspace files. Keep the local roots
/// and typed resources unambiguous on case-insensitive filesystems.
#[must_use]
pub fn allowed(path: &str) -> bool {
    if !safe(path) {
        return false;
    }
    let mut parts = path.split('/');
    let root = parts.next().unwrap_or_default();
    if ROOT_FILES
        .iter()
        .any(|file| root.eq_ignore_ascii_case(file))
    {
        return ROOT_FILES.contains(&path);
    }
    match root.to_ascii_lowercase().as_str() {
        ".local" | "repositories" => false,
        "docs" => path.starts_with("docs/"),
        ".agents" => {
            let Some(dir) = parts.next() else {
                return false;
            };
            root == ".agents"
                && (!dir.eq_ignore_ascii_case("skills") || (dir == "skills" && parts.count() >= 2))
        }
        _ => true,
    }
}

#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.contains("--")
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Debug, PartialEq, Eq)]
pub enum Violation<'a> {
    Scope(&'a str),
    Structure(&'a str),
}

/// Check all files in a Git tree, including the unchanged base entries.
/// # Errors
/// Return a representative offending path or incomplete package name.
pub fn layout<'a>(entries: impl Iterator<Item = (&'a str, &'a str)>) -> Result<(), Violation<'a>> {
    let mut spellings = BTreeMap::new();
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut packages = BTreeSet::new();
    for (path, mode) in entries {
        if !valid_mode(mode) {
            return Err(Violation::Structure(path));
        }
        if !allowed(path) {
            return Err(Violation::Scope(path));
        }
        for (idx, _) in path.match_indices('/').chain([(path.len(), "")]) {
            let item = &path[..idx];
            if idx != path.len() {
                dirs.insert(item);
            }
            let key = item.nfc().collect::<String>().to_lowercase();
            if spellings.insert(key, item).is_some_and(|old| old != item) || files.contains(item) {
                return Err(Violation::Structure(path));
            }
        }
        if dirs.contains(path) {
            return Err(Violation::Structure(path));
        }
        files.insert(path);
        if let Some((name, _)) = path
            .strip_prefix(".agents/skills/")
            .and_then(|s| s.split_once('/'))
        {
            packages.insert(name);
        }
    }
    for name in packages {
        if !valid_name(name) || !files.contains(format!(".agents/skills/{name}/SKILL.md").as_str())
        {
            return Err(Violation::Structure(name));
        }
    }
    Ok(())
}

#[must_use]
pub fn valid_metadata(raw: &str) -> Option<(String, String)> {
    let value = frontmatter(raw)?;
    let name = value["name"].as_str()?;
    let purpose = value["description"].as_str()?;
    (valid_name(name) && !purpose.trim().is_empty() && purpose.chars().count() <= 1024)
        .then(|| (name.to_owned(), purpose.trim().to_owned()))
}

#[must_use]
pub fn frontmatter(raw: &str) -> Option<serde_yaml_ng::Value> {
    let mut lines = raw.lines();
    if lines.next()? != "---" {
        return None;
    }
    let mut front = String::new();
    for line in lines {
        if line == "---" {
            return serde_yaml_ng::from_str(&front).ok();
        }
        front.push_str(line);
        front.push('\n');
    }
    None
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub version: u32,
    pub repositories: Vec<Entry>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: u64,
    pub name: String,
    pub description: String,
    pub url: String,
}

#[must_use]
pub fn valid_repository(name: &str) -> bool {
    name.split('/').count() == 2
        && safe(name)
        && name.split('/').all(|part| {
            !part.starts_with(['.', '-'])
                && !part.to_ascii_lowercase().ends_with(".git")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

#[derive(Debug)]
pub enum CatalogError {
    Malformed,
    Version,
    Name,
    Entry(String),
}

/// # Errors
/// Reject malformed, ambiguous or noncanonical repository catalogs.
pub fn catalog(bytes: &[u8]) -> Result<Catalog, CatalogError> {
    let catalog: Catalog = serde_yaml_ng::from_slice(bytes).map_err(|_| CatalogError::Malformed)?;
    if catalog.version != 1 {
        return Err(CatalogError::Version);
    }
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    for entry in &catalog.repositories {
        if !valid_repository(&entry.name) {
            return Err(CatalogError::Name);
        }
        if entry.id == 0
            || !ids.insert(entry.id)
            || !names.insert(entry.name.to_ascii_lowercase())
            || entry.description.trim().is_empty()
            || entry.url != format!("https://github.com/{}.git", entry.name)
        {
            return Err(CatalogError::Entry(entry.name.clone()));
        }
    }
    Ok(catalog)
}

#[derive(Debug, Copy, Clone)]
pub enum Metadata<'a> {
    Catalog,
    Skill(&'a str),
}

#[must_use]
pub fn metadata(path: &str) -> Option<Metadata<'_>> {
    if path == "repositories.yaml" {
        return Some(Metadata::Catalog);
    }
    match path.strip_prefix(".agents/skills/")?.split_once('/')? {
        (name, "SKILL.md") => Some(Metadata::Skill(name)),
        _ => None,
    }
}

impl Metadata<'_> {
    #[must_use]
    pub fn valid(self, bytes: &[u8]) -> bool {
        match self {
            Self::Catalog => catalog(bytes).is_ok(),
            Self::Skill(name) => std::str::from_utf8(bytes)
                .ok()
                .and_then(valid_metadata)
                .is_some_and(|(actual, _)| actual == name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_documents_use_the_portable_tree_rules() {
        assert!(
            layout(
                [
                    ("docs/README.md", "100644"),
                    ("docs/项目/images/map.png", "100644")
                ]
                .into_iter()
            )
            .is_ok()
        );
        for path in [
            "docs",
            "docs/",
            "docs//file",
            "docs/../file",
            "docs/.git/config",
            ".local/docs/file",
        ] {
            assert!(!allowed(path), "{path}");
        }
        assert!(layout([("docs/link", "120000")].into_iter()).is_err());
    }

    #[test]
    fn custom_paths_preserve_local_and_typed_resources() {
        let files = [
            ("Makefile", "100644"),
            ("scripts/skill_check.py", "100644"),
            ("tools/check/run.sh", "100755"),
            (".agents/tools/check.py", "100644"),
            ("docs-old/file", "100644"),
            ("repositories-old/file", "100644"),
            ("examples/repositories/test", "100644"),
        ];
        assert!(layout(files.into_iter()).is_ok());
        for path in [
            "scripts/",
            "scripts//file",
            "scripts/../file",
            "scripts/.git/config",
            ".local",
            ".local/scripts/file",
            ".LOCAL/note",
            "repositories",
            "repositories/project/scripts/file",
            "Repositories/repo",
            ".agents",
            ".agents/skills",
            ".agents/skills/run.py",
            ".Agents/skills/tool/SKILL.md",
            ".agents/Skills/tool/script",
            "repositories.yaml/file",
            "REPOSITORIES.YAML",
        ] {
            assert_eq!(
                layout([(path, "100644")].into_iter()),
                Err(Violation::Scope(path)),
                "{path}"
            );
        }
        for mode in ["120000", "160000"] {
            assert_eq!(
                layout([("scripts/link", mode)].into_iter()),
                Err(Violation::Structure("scripts/link"))
            );
        }
    }

    #[test]
    fn exact_utf8_and_depth_limits() {
        let segment = format!("{}z", "é".repeat(127));
        assert!(safe(&segment));
        assert!(!safe(&format!("{segment}z")));
        let path = format!("{}x/y", format!("{segment}/").repeat(15) + &"a".repeat(253));
        assert_eq!(path.len(), 4096);
        assert!(safe(&path));
        assert!(!safe(&format!("{path}z")));
        let deep = format!("{}x", "d/".repeat(127));
        assert!(safe(&deep));
        assert!(!safe(&format!("{deep}/x")));
        for bad in [
            "/file",
            "dir/",
            "dir//file",
            "dir/.GIT/file",
            "path.",
            "path ",
            "a\\b",
            "a\0b",
            "../file",
        ] {
            assert!(!safe(bad), "{bad}");
        }
        let message = "é".repeat(4096);
        assert!(valid_message(&message));
        assert!(!valid_message(&format!("{message}a")));
        for bad in [
            "",
            " body",
            "body\r",
            "body\0text",
            "body\n\tTeAm-Harness-Note: x",
        ] {
            assert!(!valid_message(bad));
        }
    }

    #[test]
    fn full_candidate_includes_unselected_ancestors_and_modes() {
        let skill = (".agents/skills/a/SKILL.md", "100644");
        let file = (".agents/skills/a/résumé/a", "100755");
        assert!(layout([file, skill].into_iter()).is_ok());
        assert!(layout([file].into_iter()).is_err());
        for other in [
            (".agents/skills/a/Re\u{301}sume\u{301}/b", "100644"),
            (".agents/skills/a/résumé", "100644"),
            ("AGENTS.md", "120000"),
            ("README.md", "160000"),
            (".agents/skills/b--c/SKILL.md", "100644"),
        ] {
            for entries in [[file, skill, other], [other, skill, file]] {
                assert!(layout(entries.into_iter()).is_err());
            }
        }
    }

    #[test]
    fn front_matter_and_catalog() {
        let skill = metadata(".agents/skills/tool/SKILL.md").unwrap();
        let doc = |name: &str, n| {
            format!(
                "---\r\nname: {name}\r\ndescription: {}\r\n---\r\n",
                "测".repeat(n)
            )
        };
        assert!(skill.valid(doc("tool", 1024).as_bytes()));
        assert!(!skill.valid(doc("tool", 1025).as_bytes()));
        assert!(!skill.valid(doc("other", 1).as_bytes()));
        assert!(!skill.valid(b"---\nname: tool\ndescription: true\n---"));
        assert!(valid_name(&"x".repeat(64)));
        assert!(!valid_name(&"x".repeat(65)));
        let entry = |id, name: &str| {
            format!(
                "- id: {id}\n  name: {name}\n  description: Test\n  url: https://github.com/{name}.git\n"
            )
        };
        let first = format!("version: 1\nrepositories:\n{}", entry(1, "org/name"));
        assert!(catalog(first.as_bytes()).is_ok());
        for bad in [
            entry(2, "Org/Name"),
            entry(1, "org/new"),
            entry(0, "org/new"),
            entry(2, "org/name.GIT"),
            entry(2, "-org/name"),
            entry(2, "org/.hidden"),
            entry(2, "org/-hidden"),
            entry(2, "org/new").replace("https:", "http:"),
        ] {
            assert!(catalog(format!("{first}{bad}").as_bytes()).is_err());
        }
    }
}
