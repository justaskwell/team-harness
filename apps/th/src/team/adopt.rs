//! Combine the remaining private tree, then commit a recoverable ref/index/file transition.
use super::{
    Error, Result, Team, conflict,
    git::{
        self, BASE, Entry, PUBLISHED, Tree, ZERO, collision, entry_path, oid, set, shared,
        work_entry,
    },
    publish::Preview,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

#[derive(Serialize, Deserialize)]
struct Change {
    path: String,
    before: Option<Entry>,
    after: Option<Entry>,
}
#[derive(Serialize, Deserialize)]
struct Plan {
    format: u8,
    binding: super::OperationBinding,
    branch: String,
    base: String,
    head: String,
    target: String,
    candidate: String,
    old_index: String,
    new_index: String,
    edits: Vec<Change>,
}
fn digest(path: &Path) -> Result<String> {
    if !path.try_exists()? {
        return Ok("missing".to_owned());
    }
    if !path.symlink_metadata()?.is_file() {
        return Err(collision("index"));
    }
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}
fn stale() -> Error {
    conflict(
        "LOCAL_STATE_CHANGED",
        "Checkout or staging changed during adoption. Inspect Git status and saved history before resuming.",
    )
}
fn busy() -> Error {
    conflict(
        "GIT_BUSY",
        "Finish the other Git operation before running th sync.",
    )
}
fn same_file(a: &Path, b: &Path) -> Result<bool> {
    let a = a.symlink_metadata()?;
    let b = b.symlink_metadata()?;
    Ok(a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino())
}
impl Team<'_> {
    pub(super) fn managed(&self) -> Result<String> {
        let branch = self.branch()?;
        let path = self.state.join("branch");
        if path.try_exists()? {
            if fs::read_to_string(path)? != branch {
                return Err(conflict(
                    "BRANCH_CHANGED",
                    "Switch back to the managed branch before proceeding.",
                ));
            }
        } else if self.reference(BASE)?.is_none() {
            self.save_bytes("branch", branch.as_bytes())?;
        } else {
            return Err(stale());
        }
        for name in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-merge",
            "rebase-apply",
            "BISECT_START",
            "sequencer",
        ] {
            if self.root.join(".git").join(name).try_exists()? {
                return Err(busy());
            }
        }
        Ok(branch)
    }
    fn merged_commit(
        &self,
        base: &str,
        head: &str,
        target: &str,
        receipt: Option<(&Preview, &str)>,
    ) -> Result<String> {
        if head == ZERO || head == base && receipt.is_none() {
            return Ok(target.into());
        }
        if !self.ancestor(base, head)? {
            return Err(stale());
        }
        let mut local = head.to_owned();
        let mut merge_base = base;
        if let Some((preview, p)) = receipt {
            if preview.base != base
                || self.git(&["rev-parse", &format!("{p}^")])? != base
                || self.git(&["rev-parse", &format!("{p}^{{tree}}")])? != preview.expected_tree
                || !self.ancestor(p, target)?
                || !self.ancestor(&preview.head, head)?
                || preview.branch != self.branch()?
            {
                return Err(stale());
            }
            merge_base = p;
            let h = self.entries(Some(head))?;
            let mut modified = h.clone();
            for item in &preview.changes {
                if h.get(&item.path) == item.committed.as_ref() {
                    set(&mut modified, &item.path, item.selected.as_ref());
                }
            }
            if modified != h {
                let tree = self.write_tree(head, &h, &modified)?;
                local = self.commit(&tree, head)?;
            }
        }
        // A native merge of the exact target, followed by a reviewed resolution
        // commit, already includes the team's version. Re-merging against the
        // old base would repeatedly report the same resolved conflict.
        if self.ancestor(target, head)? {
            head.clone_into(&mut local);
            merge_base = target;
        }
        let result = git::run(&mut self.command(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "-z",
            &format!("--merge-base={merge_base}"),
            target,
            &local,
        ]))?;
        if !result.status.success() && result.status.code() != Some(1) {
            let mut error = crate::runtime::git_failure(&result);
            "MERGE_UNAVAILABLE".clone_into(&mut error.code);
            return Err(error);
        }
        let output = git::text(result.stdout)?;
        let mut rows = output.split('\0');
        let tree = rows.next().unwrap_or("");
        if result.status.code() == Some(1) {
            let paths: Vec<_> = rows.take_while(|p| !p.is_empty()).collect();
            return Err(conflict(
                "MERGE_CONFLICT",
                "Inspect the conflicting paths. After protecting your edits, merge the exact target with Git, commit the reviewed resolution and run th sync again.",
            ).data(json!({"paths":paths,"base":merge_base,"target":target,"head":head})));
        }
        if oid(tree)? == self.git(&["rev-parse", &format!("{target}^{{tree}}")])? {
            Ok(target.into())
        } else {
            self.commit(tree, target)
        }
    }
    fn commit(&self, tree: &str, parent: &str) -> Result<String> {
        let author = crate::runtime::git_author(self.root)?;
        let account = th_resources::team_account_trailers(
            self.team_account_name()?,
            &self.connection.account_id,
        );
        let message = format!("Personal changes\n\n{account}");
        let mut cmd = self.command(&[
            "commit-tree",
            oid(tree)?,
            "-p",
            oid(parent)?,
            "-m",
            &message,
        ]);
        cmd.env("GIT_AUTHOR_NAME", &author.name)
            .env("GIT_AUTHOR_EMAIL", &author.email)
            .env("GIT_COMMITTER_NAME", &author.name)
            .env("GIT_COMMITTER_EMAIL", &author.email);
        Ok(oid(git::text(git::checked(&mut cmd)?)?.trim())?.to_owned())
    }
    pub(super) fn adopt(&self, target: &str, receipt: Option<(&Preview, &str)>) -> Result<Value> {
        let branch = self.managed()?;
        let base = self.reference(BASE)?.unwrap_or_else(|| ZERO.into());
        let head = self.reference("HEAD")?.unwrap_or_else(|| ZERO.into());
        if (head == ZERO) != (base == ZERO) {
            return Err(stale());
        }
        if base == target {
            return Ok(json!({"adopted":base,"head":head,"changed":false}));
        }
        if base != ZERO && !self.ancestor(&base, target)? {
            return Err(stale());
        }
        if self.root.join(".git/index.lock").try_exists()? {
            return Err(busy());
        }
        let old_index = digest(&self.root.join(".git/index"))?;
        let candidate = self.merged_commit(&base, &head, target, receipt)?;
        let before = if head == ZERO {
            Tree::new()
        } else {
            self.entries(Some(&head))?
        };
        let after = self.entries(Some(&candidate))?;
        let index = self.entries(None)?;
        let (next, edits) = self.layers(&before, &after, &index, receipt)?;
        let tmp = self.state.join("index.next");
        if tmp.try_exists()? {
            fs::remove_file(&tmp)?;
        }
        if old_index == "missing" {
            git::checked(
                self.command(&["read-tree", "--empty"])
                    .env("GIT_INDEX_FILE", &tmp),
            )?;
        } else {
            fs::copy(self.root.join(".git/index"), &tmp)?;
        }
        self.update_index(&tmp, &index, &next)?;
        fs::File::open(&tmp)?.sync_all()?;
        let plan = Plan {
            format: 1,
            binding: self.binding()?,
            branch,
            base,
            head,
            target: target.into(),
            candidate,
            old_index,
            new_index: digest(&tmp)?,
            edits,
        };
        self.save("adoption.json", &plan)?;
        self.finish(&plan)
    }
    fn layers(
        &self,
        before: &Tree,
        after: &Tree,
        index: &Tree,
        receipt: Option<(&Preview, &str)>,
    ) -> Result<(Tree, Vec<Change>)> {
        let mut next = index.clone();
        let mut edits = Vec::new();
        let selected = receipt
            .into_iter()
            .flat_map(|(p, _)| p.changes.iter().map(|item| &item.path));
        for p in before
            .keys()
            .chain(after.keys())
            .chain(selected)
            .collect::<BTreeSet<_>>()
        {
            let old = before.get(p);
            let new = after.get(p);
            let published =
                receipt.and_then(|(s, _)| s.changes.iter().find(|item| &item.path == p));
            if old == new
                && published.is_none_or(|item| {
                    item.selected.as_ref() == new || item.committed.as_ref() != old
                })
            {
                continue;
            }
            if !shared(p) || new.is_some_and(|e| !matches!(e.mode.as_str(), "100644" | "100755")) {
                return Err(collision(p));
            }
            let staged = index.get(p);
            let work = work_entry(self.root, p)?;

            if let Some(item) = published
                && new == item.selected.as_ref()
            {
                // Keep a newer working edit. A different index entry may be deliberate partial staging.
                if staged == new || staged == old && item.index.as_ref() == old {
                    set(&mut next, p, new);
                }
                continue;
            }
            let expected = published.map_or(old, |item| item.selected.as_ref());
            let matched_published =
                published.is_some_and(|item| staged == old && item.index.as_ref() == old);
            if staged != expected && !matched_published
                || work.as_ref() != expected
                || entry_path(self.root, p)?.is_dir()
            {
                return Err(collision(p));
            }
            set(&mut next, p, new);
            if new != work.as_ref() {
                edits.push(Change {
                    path: p.clone(),
                    before: work,
                    after: new.cloned(),
                });
            }
        }
        Ok((next, edits))
    }
    // The refs may already have advanced when the process stopped. The
    // original base identifies the receipt until index and files also agree.
    pub(super) fn adopting_from(&self, base: &str) -> Result<bool> {
        let record = self.state.join("adoption.json");
        if !record.try_exists()? {
            return Ok(false);
        }
        let plan: Plan = super::record(&record)?;
        Ok(plan.base == base && plan.binding == self.binding()?)
    }
    pub(super) fn resume_adoption(&self) -> Result<Option<Value>> {
        let record = self.state.join("adoption.json");
        if !record.try_exists()? {
            return Ok(None);
        }
        let plan: Plan = super::record(&record)?;
        self.finish(&plan).map(Some)
    }
    fn apply_file(&self, change: &Change) -> Result<()> {
        let path = entry_path(self.root, &change.path)?;
        let current = work_entry(self.root, &change.path)?;
        if current == change.after {
            return Ok(());
        }
        if current != change.before {
            return Err(collision(&change.path));
        }
        if let Some(entry) = &change.after {
            let dir = path.parent().ok_or_else(stale)?;
            fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(&self.contents(entry)?)?;
            file.as_file().set_permissions(fs::Permissions::from_mode(
                if entry.mode == "100755" { 0o755 } else { 0o644 },
            ))?;
            file.as_file().sync_all()?;
            if work_entry(self.root, &change.path)? != change.before {
                return Err(collision(&change.path));
            }
            if change.before.is_some() {
                file.persist(path)
            } else {
                file.persist_noclobber(path)
            }
            .map_err(|e| e.error)?;
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }
    fn finish(&self, plan: &Plan) -> Result<Value> {
        if plan.format != 1 || plan.binding != self.binding()? || self.managed()? != plan.branch {
            return Err(stale());
        }
        let git = self.root.join(".git");
        let tmp = self.state.join("index.next");
        let index = git.join("index");
        let lock = git.join("index.lock");
        let h = self.reference("HEAD")?.unwrap_or_else(|| ZERO.into());
        let b = self.reference(BASE)?.unwrap_or_else(|| ZERO.into());
        let before = h == plan.head && b == plan.base;
        let after = h == plan.candidate && b == plan.target;
        let published = self.reference(PUBLISHED)?.ok_or_else(stale)?;
        if (!before && !after)
            || !self.ancestor(&plan.target, &published)?
            || !self.ancestor(&plan.target, &plan.candidate)?
            || digest(&tmp)? != plan.new_index
        {
            return Err(stale());
        }
        let current = digest(&index)?;
        if current != plan.old_index && (!after || current != plan.new_index) {
            return Err(stale());
        }
        for edit in &plan.edits {
            let work = work_entry(self.root, &edit.path)?;
            if work != edit.before && (!after || work != edit.after) {
                return Err(collision(&edit.path));
            }
        }
        let recovery = format!("refs/team/recovery/{}/{}", plan.base, plan.head);
        if before || current != plan.new_index || lock.try_exists()? {
            if lock.try_exists()? {
                if !same_file(&tmp, &lock)? {
                    return Err(busy());
                }
            } else {
                fs::hard_link(&tmp, &lock).map_err(|_| busy())?;
            }
            if digest(&index)? != current || self.branch()? != plan.branch {
                return Err(stale());
            }
            if before {
                let mut txn = format!(
                    "update {} {} {}\nupdate {BASE} {} {}\n",
                    plan.branch,
                    oid(&plan.candidate)?,
                    plan.head,
                    oid(&plan.target)?,
                    plan.base
                );
                if plan.head != ZERO {
                    oid(&plan.base)?;
                    if self.reference(&recovery)?.is_none() {
                        writeln!(txn, "create {recovery} {}", oid(&plan.head)?).expect("string");
                    } else if self.reference(&recovery)?.as_ref() != Some(&plan.head) {
                        return Err(stale());
                    }
                }
                self.transaction(&txn)?;
            }
            fs::rename(&lock, &index)?;
        }
        for edit in &plan.edits {
            self.apply_file(edit)?;
        }
        if self.reference(BASE)?.as_ref() != Some(&plan.target)
            || self.reference("HEAD")?.as_ref() != Some(&plan.candidate)
            || digest(&index)? != plan.new_index
        {
            return Err(stale());
        }
        for edit in &plan.edits {
            if work_entry(self.root, &edit.path)? != edit.after {
                return Err(collision(&edit.path));
            }
        }
        fs::remove_file(self.state.join("adoption.json"))?;
        let _ = fs::remove_file(tmp);
        Ok(json!({
            "changed":true, "adopted":plan.target, "head":plan.candidate,
            "updated_paths":plan.edits.iter().map(|edit| &edit.path).collect::<Vec<_>>(),
            "recovery_ref":(plan.head!=ZERO).then_some(recovery),
            "agents_md":self.root.join("AGENTS.md").is_file(),
            "skills_directory":self.root.join(".agents/skills").is_dir()
        }))
    }
    pub(super) fn fingerprint(&self, target: &str) -> Result<String> {
        // A first download can be reviewed before either local ref exists.
        let base = self.reference(BASE)?;
        let adopted = base
            .as_deref()
            .map(|id| self.entries(Some(id)))
            .transpose()?;
        let incoming = self.entries(Some(target))?;
        let known = incoming.keys().chain(adopted.iter().flat_map(Tree::keys));
        let work = self.work(&[], known)?;
        let index = self.entries(None)?;
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(self.reference("HEAD")?, index, work))?)
        ))
    }
}
