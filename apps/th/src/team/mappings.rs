//! Team revisions declare aliases. Only the local checkout contains links.
use super::{Result, Team, git, invalid, view::within};
use rustix::fs::{self as at, AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs::File, path::Path};

pub(super) const CONFIG: &str = "path-mappings.yaml";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    mappings: Vec<Mapping>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mapping {
    source: String,
    target: String,
}

fn safe(path: &str) -> bool {
    th_resources::safe(path)
        && !path.contains(':')
        && !matches!(
            path.split('/')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str(),
            ".local" | ".worktrees" | "repositories" | CONFIG
        )
}

fn has_source(tree: &git::Tree, path: &str) -> bool {
    let prefix = format!("{path}/");
    tree.contains_key(path)
        || tree
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(key, _)| key.starts_with(&prefix))
}

pub(super) fn parse(bytes: &[u8], tree: &git::Tree) -> Result<Vec<Mapping>> {
    let config: Config = serde_yaml_ng::from_slice(bytes).map_err(|_| {
        invalid(
            "Expected path-mappings.yaml with a list of source and target pairs under mappings.",
        )
    })?;
    // Bound the local filesystem work a single team declaration can request.
    if config.mappings.len() > 32 {
        return Err(invalid("Choose at most 32 path mappings."));
    }
    let mut targets = BTreeSet::new();
    for m in &config.mappings {
        if !safe(&m.source) || !safe(&m.target) || !targets.insert(&m.target) {
            return Err(invalid(
                "Use unique targets and workspace-relative paths outside private directories.",
            ));
        }
        if !has_source(tree, &m.source) {
            return Err(
                invalid("A mapping source must exist in the selected team version.")
                    .data(json!({"source":m.source})),
            );
        }
    }
    // Model each destination as a leaf for collision checking only. The same
    // case, Unicode and file/directory rules apply as for a real team tree.
    let files = tree
        .iter()
        .map(|(path, e)| (path.as_str(), e.mode.as_str()));
    let aliases = targets.iter().map(|path| (path.as_str(), "100644"));
    if targets
        .iter()
        .any(|p| tree.contains_key(*p) || config.mappings.iter().any(|m| within(p, &m.source)))
        || th_resources::layout(files.chain(aliases)).is_err()
    {
        return Err(invalid(
            "Mapping targets must not overlap sources, shared files or other targets.",
        ));
    }
    Ok(config.mappings)
}

// Both paths have already passed the portable component checks.
fn relative(source: &str, target: &str) -> String {
    let mut src = source.split('/').peekable();
    let mut result = Vec::new();
    for part in target.split('/').take(target.matches('/').count()) {
        if result.is_empty() && src.peek() == Some(&part) {
            src.next();
        } else {
            result.push("..");
        }
    }
    result.extend(src);
    result.join("/")
}

// Pin each component before inspecting or changing children. A .git file
// denotes a linked checkout just as a .git directory denotes a repository.
fn directory(parent: &File, name: &str) -> rustix::io::Result<File> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = File::from(at::openat(parent, name, flags, Mode::empty())?);
    match at::statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(dir),
        _ => Err(Errno::EXIST),
    }
}

fn parent(root: &File, path: &str, create: bool) -> rustix::io::Result<File> {
    let mut dir = File::from(rustix::io::dup(root)?);
    let mut parts = path.split('/');
    parts.next_back();
    for part in parts {
        dir = match directory(&dir, part) {
            Err(Errno::NOENT) if create => {
                at::mkdirat(&dir, part, Mode::RWXU)?;
                directory(&dir, part)?
            }
            other => other?,
        };
    }
    Ok(dir)
}

fn leaf(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

fn source_matches(root: &File, path: &str, file: bool) -> rustix::io::Result<bool> {
    let dir = parent(root, path, false)?;
    if file {
        let stat = at::statat(&dir, leaf(path), AtFlags::SYMLINK_NOFOLLOW)?;
        Ok(FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile)
    } else {
        directory(&dir, leaf(path))?;
        Ok(true)
    }
}

fn ensure(root: &File, m: &Mapping, preview: bool) -> rustix::io::Result<&'static str> {
    let dir = match parent(root, &m.target, !preview) {
        Err(Errno::NOENT) if preview => return Ok("would_create"),
        other => other?,
    };
    let name = leaf(&m.target);
    let link = relative(&m.source, &m.target);
    match at::readlinkat(&dir, name, Vec::new()) {
        Ok(current) if current.to_bytes() == link.as_bytes() => Ok("ready"),
        Err(Errno::NOENT) if preview => Ok("would_create"),
        Err(Errno::NOENT) => {
            at::symlinkat(link.as_str(), &dir, name)?;
            Ok("created")
        }
        _ => Ok("conflict"),
    }
}

fn report(
    root: &Path,
    mappings: &[Mapping],
    tree: &git::Tree,
    preview_base: Option<&git::Tree>,
) -> Result<Vec<Value>> {
    let root = File::open(root)?;
    let mut rows = Vec::new();
    for m in mappings {
        let file = tree.contains_key(&m.source);
        let kind = if file { "file" } else { "directory" };
        let status = match source_matches(&root, &m.source, file) {
            Ok(true) => ensure(&root, m, preview_base.is_some()).unwrap_or("blocked"),
            // An incoming source can be absent until the checkout is updated.
            Err(Errno::NOENT) if preview_base.is_some_and(|base| !has_source(base, &m.source)) => {
                ensure(&root, m, true).unwrap_or("blocked")
            }
            _ => "source_unavailable",
        };
        rows.push(json!({"source":m.source,"target":m.target,"kind":kind,"status":status}));
    }
    Ok(rows)
}

// This private cache only narrows untracked discovery. It is never evidence
// of ownership or authority to replace or remove a member's files.
const CACHE: &str = "path-mappings.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cache {
    format: u8,
    links: BTreeMap<String, String>,
}

#[derive(Default)]
pub(super) struct Recognized(BTreeSet<(String, String)>);

impl Recognized {
    pub(super) fn matches(&self, root: &Path, target: &str) -> bool {
        let Ok(root) = File::open(root) else {
            return false;
        };
        let Ok(dir) = parent(&root, target, false) else {
            return false;
        };
        let Ok(text) = at::readlinkat(dir, leaf(target), Vec::new()) else {
            return false;
        };
        text.to_str()
            .is_ok_and(|link| self.0.contains(&(target.to_owned(), link.to_owned())))
    }
}

impl Team<'_> {
    fn mapping_cache(&self) -> Result<Cache> {
        let path = self.state.join(CACHE);
        if path.is_symlink() || path.try_exists()? {
            return super::record(&path);
        }
        Ok(Cache {
            format: 1,
            links: BTreeMap::new(),
        })
    }

    pub(super) fn recognized_links(&self, versions: [Option<&git::Tree>; 2]) -> Recognized {
        let mut known = Recognized::default();
        if let Ok(cache) = self.mapping_cache() {
            known.0.extend(cache.links);
        }
        for tree in versions.into_iter().flatten() {
            if let Some(entry) = tree.get(CONFIG)
                && let Ok(bytes) = self.contents(entry)
                && let Ok(mappings) = parse(&bytes, tree)
            {
                for m in mappings {
                    let link = relative(&m.source, &m.target);
                    known.0.insert((m.target, link));
                }
            }
        }
        known
    }

    pub(super) fn mapping_report(
        &self,
        tree: &git::Tree,
        preview_base: Option<&git::Tree>,
    ) -> Result<Value> {
        let Some(entry) = tree.get(CONFIG) else {
            return Ok(Value::Null);
        };
        let mappings = parse(&self.contents(entry)?, tree)?;
        if preview_base.is_none_or(|base| base.get(CONFIG) == Some(entry))
            && git::work_entry(self.root, CONFIG)?.as_ref() != Some(entry)
        {
            return Ok(json!([{"target":CONFIG,"status":"local_changes"}]));
        }
        let mut cache = self.mapping_cache()?;
        let mut rows = report(self.root, &mappings, tree, preview_base)?;
        if preview_base.is_some() {
            return Ok(Value::Array(rows));
        }
        let mut changed = false;
        for (i, m) in mappings.iter().enumerate() {
            if matches!(rows[i]["status"].as_str(), Some("created" | "ready")) {
                let text = relative(&m.source, &m.target);
                if cache.links.get(&m.target) != Some(&text) {
                    cache.links.insert(m.target.clone(), text);
                    changed = true;
                }
            }
        }
        if changed && self.save(CACHE, &cache).is_err() {
            rows.push(json!({"target":CONFIG,"status":"record_failed"}));
        }
        Ok(Value::Array(rows))
    }

    pub(super) fn apply_mappings(&self, revision: &str) -> Result<Value> {
        self.mapping_report(&self.entries(Some(revision))?, None)
    }
}

pub(super) fn attach(result: &mut Value, report: Result<Value>) {
    let value = report.unwrap_or_else(|_| json!([{"target":CONFIG,"status":"check_failed"}]));
    if !value.is_null() {
        result["mappings"] = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn tree() -> git::Tree {
        ["src/readme", "src/dir/a", "other/file"]
            .into_iter()
            .map(|name| {
                (
                    name.to_owned(),
                    git::Entry {
                        mode: "100644".into(),
                        oid: git::blob(b"sample"),
                    },
                )
            })
            .collect()
    }

    fn mapping(source: &str, target: &str) -> Mapping {
        Mapping {
            source: source.into(),
            target: target.into(),
        }
    }

    #[test]
    fn portable_paths_no_private_or_overlapping_aliases() {
        let tree = tree();
        for path in [
            "/absolute",
            "../outside",
            "name/../x",
            "dir/.git/config",
            "repositories/x",
            ".LOCAL/x",
            ".worktrees/x",
            "a\\b",
            CONFIG,
            "src/dir",
            "src/dir/nested",
            "src",
            "other/file/child",
            "OTHER/File",
        ] {
            let bytes = json!({"mappings":[{"source":"src/dir","target":path}]}).to_string();
            assert!(parse(bytes.as_bytes(), &tree).is_err(), "{path}");
        }
        for pair in [
            ("d", "d"),
            ("d", "D"),
            ("d", "d/sub"),
            ("d/sub", "d"),
            ("alias", "src/dir/sub"),
            ("é", "e\u{301}"),
        ] {
            let bytes = json!({"mappings":[{"source":"src/dir","target":pair.0},
                {"source":"other/file","target":pair.1}]})
            .to_string();
            assert!(parse(bytes.as_bytes(), &tree).is_err(), "{pair:?}");
        }
        for source in ["missing", "src/di", "alias", ".local/data", "../outside"] {
            let bytes = json!({"mappings":[{"source":"src/dir","target":"alias"},
                {"source":source,"target":"second"}]})
            .to_string();
            assert!(parse(bytes.as_bytes(), &tree).is_err());
        }
    }

    #[test]
    fn relative_to_the_destination_parent() {
        assert_eq!(relative("dir/a", "dir/alias"), "a");
        assert_eq!(relative("src/dir/a", "src/copy/sub/file"), "../../dir/a");
        assert_eq!(relative("src/dir", "out/data"), "../src/dir");
        assert_eq!(relative("src/dir", "top"), "src/dir");
    }

    #[test]
    fn redirected_parents_nested_checkouts_and_existing_leaves_stay_intact() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("src/dir")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root.join("redirect")).unwrap();
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/.git"), "worktree").unwrap();
        symlink("missing", root.join("broken")).unwrap();
        fs::write(root.join("mine"), "original").unwrap();
        let paths = ["redirect/sub/data", "nested/data", "broken", "mine"]
            .map(|path| mapping("src/dir", path));
        let rows = report(root, &paths, &tree(), None).unwrap();
        assert_eq!(rows[0]["status"], "blocked");
        assert_eq!(rows[1]["status"], "blocked");
        assert_eq!(rows[2]["status"], "conflict");
        assert_eq!(rows[3]["status"], "conflict");
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
        assert!(!root.join("nested/data").is_symlink());
        assert_eq!(
            fs::read_link(root.join("broken")).unwrap(),
            Path::new("missing")
        );
        assert_eq!(fs::read_to_string(root.join("mine")).unwrap(), "original");
    }

    #[test]
    fn missing_redirected_and_wrong_type_sources_never_create_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("src/readme")).unwrap();
        fs::write(root.join("src/dir"), "wrong type").unwrap();
        symlink("src", root.join("other")).unwrap();
        symlink("src/dir", root.join("alias")).unwrap();
        let paths = ["src/readme", "src/dir", "other/file", "alias", "missing"]
            .map(|path| mapping(path, "out/copy"));
        let mut tree = tree();
        for key in ["alias", "missing"] {
            tree.insert(key.into(), tree["src/readme"].clone());
        }
        for preview in [Some(&tree), None] {
            let rows = report(root, &paths, &tree, preview).unwrap();
            assert!(rows.iter().all(|r| r["status"] == "source_unavailable"));
        }
        assert!(!root.join("out").exists());
    }
}
