//! Plumbing uses temporary indexes. No command stages changes in the caller's index.
use super::{Error, Result, Team, conflict, invalid};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha1::{Digest, Sha1};
use std::fmt::Write as _;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Seek, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

pub(super) const BASE: &str = "refs/team/base";
pub(super) const PUBLISHED: &str = "refs/team/published";
pub(super) const VERIFIED: &str = "refs/team/verified";
pub(super) const ZERO: &str = "0000000000000000000000000000000000000000";

pub(super) fn oid(v: &str) -> Result<&str> {
    if v.len() == 40 && v.as_bytes().iter().all(u8::is_ascii_hexdigit) && v != ZERO {
        Ok(v)
    } else {
        Err(invalid("Expected a full, nonzero Git object ID"))
    }
}
pub(super) fn run(cmd: &mut Command) -> Result<Output> {
    crate::runtime::output(cmd.env("LC_ALL", "C"), 90, u64::MAX).map_err(|e| {
        if e.code == "COMMAND_TIMEOUT" {
            Error::new(
                1,
                "GIT_TIMEOUT",
                "Git timed out. Check saved state before retrying.",
            )
        } else {
            e
        }
    })
}
pub(super) fn checked(cmd: &mut Command) -> Result<Vec<u8>> {
    let result = run(cmd)?;
    if result.status.success() {
        Ok(result.stdout)
    } else {
        Err(crate::runtime::git_failure(&result))
    }
}
pub(super) fn text(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| invalid("Git reported a non-UTF-8 path"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Entry {
    pub mode: String,
    pub oid: String,
}
pub(super) type Tree = BTreeMap<String, Entry>;
pub(super) fn set(tree: &mut Tree, path: &str, value: Option<&Entry>) {
    if let Some(v) = value {
        tree.insert(path.to_owned(), v.clone());
    } else {
        tree.remove(path);
    }
}
pub(super) use th_resources::allowed as shared;

pub(super) fn entry_path(root: &Path, p: &str) -> Result<PathBuf> {
    if !shared(p) {
        return Err(invalid("Path outside the publication boundary"));
    }
    let path = root.join(p);
    for dir in path.ancestors().skip(1).take_while(|x| *x != root) {
        if dir.is_symlink() {
            return Err(collision(p));
        }
        // A nested checkout can use a .git directory or a worktree pointer.
        match dir.join(".git").symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(collision(p)),
        }
    }
    if path.is_symlink() {
        return Err(collision(p));
    }
    Ok(path)
}
pub(super) fn collision(path: &str) -> Error {
    conflict("LOCAL_OVERLAP","A local file, directory or symbolic link needs attention before adoption. Preserve edits and retry.").data(json!({"path":path}))
}
pub(super) fn blob(bytes: &[u8]) -> String {
    let mut hash = Sha1::new();
    hash.update(format!("blob {}\0", bytes.len()));
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}
pub(super) fn work_entry(root: &Path, p: &str) -> Result<Option<Entry>> {
    let file = entry_path(root, p)?;
    match file.symlink_metadata() {
        Ok(m) if m.is_file() => Ok(Some(Entry {
            mode: if m.permissions().mode() & 0o100 != 0 {
                "100755"
            } else {
                "100644"
            }
            .into(),
            oid: blob(&fs::read(file)?),
        })),
        Ok(m) if m.is_dir() => Ok(None),
        // An existing file may block a parent directory. Reject that overlap
        // before adopting the new ref even when the leaf itself is absent.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(collision(p)),
    }
}
impl Team<'_> {
    // Even writing a candidate tree for a diff creates objects. Keep dry runs
    // entirely in a disposable object store backed by the checkout's objects.
    pub(super) fn use_scratch_objects(&mut self) -> Result<()> {
        let objects = self.git(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ])?;
        if objects.contains(['\n', '\r']) {
            return Err(invalid("Unsupported Git object path"));
        }
        let scratch = tempfile::tempdir_in(&self.state)?;
        fs::create_dir(scratch.path().join("info"))?;
        fs::write(
            scratch.path().join("info/alternates"),
            format!("{objects}\n"),
        )?;
        self.scratch_objects = Some(scratch);
        Ok(())
    }
    pub(super) fn repository(&self) -> Repository<'_> {
        Repository {
            root: self.root,
            objects: self.scratch_objects.as_ref().map(tempfile::TempDir::path),
        }
    }
    // A sandbox can allow workspace writes while denying the system temp directory.
    fn input(&self, command: &mut Command, bytes: &[u8]) -> Result<()> {
        let mut f = tempfile::tempfile_in(&self.state)?;
        f.write_all(bytes)?;
        f.rewind()?;
        command.stdin(f);
        Ok(())
    }

    pub(super) fn command(&self, args: &[&str]) -> Command {
        self.repository().command(args)
    }
    pub(super) fn git(&self, args: &[&str]) -> Result<String> {
        self.repository().git(args)
    }
    pub(super) fn reference(&self, name: &str) -> Result<Option<String>> {
        self.repository().reference(name)
    }
    pub(super) fn transaction(&self, updates: &str) -> Result<()> {
        let mut cmd = self.command(&["update-ref", "--stdin"]);
        self.input(&mut cmd, updates.as_bytes())?;
        checked(&mut cmd).map_err(|_| {
            conflict(
                "REF_CHANGED",
                "Git references changed. Inspect status before retrying.",
            )
        })?;
        Ok(())
    }
    pub(super) fn ancestor(&self, a: &str, b: &str) -> Result<bool> {
        let o = run(&mut self.command(&["merge-base", "--is-ancestor", oid(a)?, oid(b)?]))?;
        match o.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(invalid("Incomplete Git history")),
        }
    }
    pub(super) fn branch(&self) -> Result<String> {
        let branch = self
            .git(&["symbolic-ref", "--quiet", "HEAD"])
            .map_err(|_| conflict("BRANCH_REQUIRED", "Return to the managed branch."))?;
        if !branch.starts_with("refs/heads/") {
            return Err(invalid("Unsupported branch"));
        }
        Ok(branch)
    }
    pub(super) fn entries(&self, tree: Option<&str>) -> Result<Tree> {
        self.repository().entries(tree)
    }
    pub(super) fn work(&self, filters: &[String], versions: [Option<&Tree>; 2]) -> Result<Tree> {
        // Only expand user-specified directories and the original defaults.
        // Team paths stay exact even if they are now ignored or absent from the index.
        let mut command = self.command(&[
            "ls-files",
            "-z",
            "-t",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ]);
        command.args(th_resources::default_paths()).args(filters);
        let local = text(checked(&mut command)?)?;
        let mut paths = BTreeSet::new();
        let links = std::cell::OnceCell::new();
        for row in local.split_terminator('\0') {
            let (tag, path) = row
                .split_once(' ')
                .ok_or_else(|| invalid("Invalid Git file listing"))?;
            // Never skip an explicit selection or a tracked or incoming file.
            // A changed link must still produce the normal overlap error.
            if tag == "?"
                && !filters.iter().any(|p| p == path)
                && self.root.join(path).is_symlink()
                && links
                    .get_or_init(|| self.recognized_links(versions))
                    .matches(self.root, path)
            {
                continue;
            }
            paths.insert(path);
        }
        for path in versions.into_iter().flatten().flat_map(Tree::keys) {
            paths.insert(path);
        }
        let mut result = Tree::new();
        for p in paths.into_iter().filter(|p| shared(p)) {
            set(&mut result, p, work_entry(self.root, p)?.as_ref());
        }
        Ok(result)
    }
    pub(super) fn update_index(&self, file: &Path, before: &Tree, after: &Tree) -> Result<()> {
        let mut lines = String::new();
        for p in before.keys().filter(|p| !after.contains_key(*p)) {
            write!(lines, "0 {ZERO}\t{p}\0").expect("string");
        }
        for (p, e) in after.iter().filter(|(p, e)| before.get(*p) != Some(*e)) {
            write!(lines, "{} {}\t{p}\0", e.mode, oid(&e.oid)?).expect("string");
        }
        if lines.is_empty() {
            return Ok(());
        }
        let mut cmd = self.command(&["update-index", "-z", "--index-info"]);
        cmd.env("GIT_INDEX_FILE", file);
        self.input(&mut cmd, lines.as_bytes())?;
        checked(&mut cmd)?;
        Ok(())
    }
    pub(super) fn write_tree(&self, base: &str, before: &Tree, after: &Tree) -> Result<String> {
        let scratch = tempfile::tempdir_in(&self.state)?;
        let file = scratch.path().join("index");
        checked(
            self.command(&["read-tree", oid(base)?])
                .env("GIT_INDEX_FILE", &file),
        )?;
        self.update_index(&file, before, after)?;
        Ok(text(checked(
            self.command(&["write-tree"]).env("GIT_INDEX_FILE", &file),
        )?)?
        .trim()
        .into())
    }
    pub(super) fn contents(&self, e: &Entry) -> Result<Vec<u8>> {
        self.repository().contents(e)
    }
    pub(super) fn store_blob(&self, bytes: &[u8]) -> Result<String> {
        let mut cmd = self.command(&["hash-object", "-w", "--stdin"]);
        self.input(&mut cmd, bytes)?;
        Ok(text(checked(&mut cmd)?)?.trim().into())
    }
    pub(super) fn patch(&self, a: &str, b: &str) -> Result<String> {
        let out = checked(&mut self.command(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            oid(a)?,
            oid(b)?,
            "--",
        ]))?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

// A seed has Git objects but no member connection or workspace state.
pub(super) struct Repository<'a> {
    pub root: &'a Path,
    pub objects: Option<&'a Path>,
}

impl Repository<'_> {
    pub(super) fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(k);
            }
        }
        if let Some(dir) = self.objects {
            cmd.env("GIT_OBJECT_DIRECTORY", dir);
        }
        cmd.current_dir(self.root)
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.splitIndex=false",
            ])
            .args(args);
        cmd
    }
    pub(super) fn git(&self, args: &[&str]) -> Result<String> {
        Ok(text(checked(&mut self.command(args))?)?
            .trim_end()
            .to_owned())
    }
    pub(super) fn reference(&self, name: &str) -> Result<Option<String>> {
        let o = run(&mut self.command(&["rev-parse", "--verify", "--quiet", name]))?;
        if o.status.code() == Some(1) {
            return Ok(None);
        }
        if !o.status.success() {
            return Err(invalid("Cannot resolve managed Git ref"));
        }
        Ok(Some(oid(text(o.stdout)?.trim())?.into()))
    }
    pub(super) fn entries(&self, tree: Option<&str>) -> Result<Tree> {
        let data = if let Some(t) = tree {
            self.git(&["ls-tree", "-rz", oid(t)?])?
        } else {
            self.git(&["ls-files", "--stage", "-z"])?
        };
        let mut items = Tree::new();
        for line in data.split_terminator('\0') {
            let (info, path) = line
                .split_once('\t')
                .ok_or_else(|| invalid("Invalid Git entry"))?;
            let parts: Vec<_> = info.split(' ').collect();
            if parts.len() != 3 || (tree.is_none() && parts[2] != "0") {
                return Err(collision(path));
            }
            let object = if tree.is_some() { parts[2] } else { parts[1] };
            items.insert(
                path.to_owned(),
                Entry {
                    mode: parts[0].into(),
                    oid: oid(object)?.into(),
                },
            );
        }
        Ok(items)
    }
    pub(super) fn contents(&self, e: &Entry) -> Result<Vec<u8>> {
        checked(&mut self.command(&["cat-file", "blob", oid(&e.oid)?]))
    }
}
