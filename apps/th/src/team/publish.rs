//! Selection expands only explicit, eligible paths. A digest names the entire
//! immutable snapshot. Its associated request file is saved before sending.
use super::{
    ArgMatches, Error, Result, Team, Value, conflict,
    git::{self, BASE, Entry, Tree, entry_path, oid, shared},
    invalid,
    view::{self, View},
};
use crate::runtime::prompt;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    time::{Duration, Instant},
};
use th_resources::GitAuthor;
use uuid::Uuid;

const MAX_PUBLICATION_BYTES: usize = 4 * 1024 * 1024;
const TOO_LARGE: &str =
    "Encoded request exceeds the 4 MiB client limit. Review a smaller selection.";

#[derive(Serialize, Deserialize)]
pub(super) struct Item {
    pub path: String,
    pub committed: Option<Entry>,
    pub index: Option<Entry>,
    work: Option<Entry>,
    pub selected: Option<Entry>,
    source: String,
    pub wire: Value,
    pub bytes: usize,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Preview {
    format: u8,
    binding: super::OperationBinding,
    pub branch: String,
    pub base: String,
    pub head: String,
    pub expected_tree: String,
    pub changes: Vec<Item>,
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    author: Option<GitAuthor>,
    patch: String,
    remaining: Vec<String>,
    warnings: Vec<String>,
    // Keep existing saved review IDs stable. This local explanation never goes on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skill_impact: Option<Vec<Value>>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Submission {
    format: u8,
    binding: super::OperationBinding,
    pub preview_id: String,
    pub request_id: String,
    pub base: String,
    pub status: String,
    pub commit: Option<String>,
    pub tree: String,
    #[serde(default)]
    continuation: Option<String>,
    reason: Option<String>,
    // A review from an older client first records its author at confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    author: Option<GitAuthor>,
    // Keep the original profile label on retry, even after the member is renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team_account_name: Option<String>,
}
impl Submission {
    pub fn pending(&self) -> bool {
        self.status == "pending"
    }
    fn save(&self, t: &Team) -> Result<()> {
        t.save(&format!("req-{}.json", self.preview_id), self)
    }
    fn payload(&self, preview: &Preview, lookup: bool) -> Value {
        let mut data = preview.payload(
            &self.request_id,
            lookup,
            preview.author.as_ref().or(self.author.as_ref()),
        );
        if let Some(name) = &self.team_account_name {
            data["team_account_name"] = json!(name);
        }
        data
    }
    pub fn summary(&self) -> Value {
        json!({"preview_id":self.preview_id,"request_id":self.request_id,"status":self.status,"base":self.base,"commit":self.commit,"tree":self.tree,"reason":self.reason})
    }
    fn unresolved(&self) -> Error {
        Error::new(
            5,
            "RECEIPT_PENDING",
            "Publication unconfirmed. Run th status before retrying. The original request is saved.",
        )
        .data(self.summary())
    }
}
impl Preview {
    fn id(&self) -> Result<String> {
        Ok(format!("p_{:x}", Sha256::digest(serde_json::to_vec(self)?)))
    }
    pub(super) fn paths(&self) -> Vec<&str> {
        self.changes.iter().map(|item| item.path.as_str()).collect()
    }
    fn payload(&self, id: &str, lookup: bool, author: Option<&GitAuthor>) -> Value {
        let mut v = json!({"request_id":id,"base":self.base,"expected_tree":self.expected_tree,"message":self.message});
        if let Some(author) = author {
            v["author"] = json!(author);
        }
        if !lookup {
            v["files"] = self.changes.iter().map(|e| e.wire.clone()).collect();
            v["scope"] = json!(self.paths());
        }
        v
    }
    fn encoded_bytes(&self) -> Result<usize> {
        let payload = self.payload(
            "00000000-0000-0000-0000-000000000000",
            false,
            self.author.as_ref(),
        );
        Ok(serde_json::to_vec(&payload)?.len())
    }
    fn details(&self, team: &Team<'_>, bytes: usize) -> Value {
        let raw = self.changes.iter().map(|c| c.bytes).sum::<usize>();
        let selected = self
            .changes
            .iter()
            .map(|item| {
                json!({
                    "path": item.path, "source": item.source,
                    "version": item.selected, "delete": item.selected.is_none()
                })
            })
            .collect::<Vec<_>>();
        // Display the current alias without making a rename invalidate a frozen approval.
        let personal = self.head != self.base;
        let mut warnings = self.warnings.clone();
        if self.skill_impact.is_none() {
            warnings.push("No Skill impact assessment was saved with this review. Check a fresh preview for dependencies and schedule changes.".into());
        }
        if bytes > MAX_PUBLICATION_BYTES {
            warnings.push(TOO_LARGE.into());
        }
        if personal {
            warnings.push(super::PERSONAL_HISTORY.into());
        }
        json!({
            "message": self.message,
            "author": self.author,
            "team": team.connection.record["alias"], "connection_id": self.binding.connection_id,
            "workspace_id": self.binding.workspace_id, "account_id": self.binding.account_id,
            "base": self.base, "head": self.head, "has_personal_commits": personal,
            "expected_tree": self.expected_tree, "paths": self.paths(),
            "files": self.changes.len(), "raw_bytes": raw, "encoded_bytes": bytes,
            "exceeds_size_limit": bytes > MAX_PUBLICATION_BYTES,
            "capacity_verified": false, "selection": selected, "remaining_files": self.remaining.len(),
            "remaining": self.remaining, "patch": self.patch, "warnings": warnings,
            "skill_impact": self.skill_impact.as_deref().unwrap_or_default()
        })
    }
    fn review(&self, team: &Team<'_>, id: &str) -> Result<Value> {
        let mut details = self.details(team, self.encoded_bytes()?);
        details["mode"] = json!("review");
        details["review_id"] = json!(id);
        details["confirm_command"] = json!([
            "th",
            "--workspace",
            team.root,
            "publish",
            "--confirm",
            id,
            "--json"
        ]);
        Ok(details)
    }
}
fn review_warnings(changes: &[Item], remaining: &[String]) -> BTreeSet<String> {
    let mut warnings = BTreeSet::new();
    for item in changes {
        let p = &item.path;
        if p == "AGENTS.md" || p.ends_with("/SKILL.md") {
            warnings.insert(format!("Review instructions and references in {p}"));
        }
        if item.selected.as_ref().is_some_and(|e| e.mode == "100755") {
            warnings.insert(format!("Review executable {p}"));
        }
    }
    if !remaining.is_empty() {
        warnings.insert("Unselected changes stay local. Only existing team versions remain available to recipients.".to_owned());
    }
    warnings
}

fn too_large(id: Option<&str>, bytes: usize) -> Error {
    let mut data = json!({"encoded_bytes":bytes,"exceeds_size_limit":true});
    if let Some(id) = id {
        data["preview_id"] = json!(id);
    }
    invalid(TOO_LARGE).data(data)
}
fn validate_message(message: &str) -> Result<()> {
    if th_resources::valid_message(message) {
        Ok(())
    } else {
        Err(invalid(
            "Use a trimmed nonempty message without reserved trailers (8192 bytes maximum)",
        ))
    }
}
fn cancelled() -> Error {
    Error::input("CANCELLED", "Publication cancelled. Nothing was sent.")
}
fn choose(eligible: &[&String]) -> Result<Vec<String>> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in eligible {
        let depth = if path.starts_with(".agents/skills/") {
            3
        } else {
            2
        };
        let key = path.split('/').take(depth).collect::<Vec<_>>().join("/");
        groups.entry(key).or_default().push((*path).clone());
    }
    let mut choices = Vec::new();
    for (k, paths) in groups {
        choices.push(paths.clone());
        eprintln!("{} [ ] {k}", choices.len());
        if paths[0] != k {
            for p in paths {
                choices.push(vec![p.clone()]);
                eprintln!("    {} [ ] {p}", choices.len());
            }
        }
    }
    let answer = prompt("Select numbers separated by spaces, 'all', or Enter to cancel:")?;
    if answer.is_empty() {
        return Err(cancelled());
    }
    if answer == "all" {
        return Ok(vec![]);
    }
    let mut selected = Vec::new();
    for s in answer.split_whitespace() {
        let index = s
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(cancelled)?;
        selected.extend(choices.get(index).ok_or_else(cancelled)?.clone());
    }
    Ok(selected)
}
fn select_source(
    team: &Team,
    view: &View,
    p: &str,
    m: &ArgMatches,
    interactive: bool,
) -> Result<bool> {
    if m.get_flag("staged") {
        return Ok(true);
    }
    if m.get_flag("worktree") {
        return Ok(false);
    }
    let i = view.index.get(p);
    if i == view.work.get(p) {
        return Ok(i != view.committed.get(p));
    }
    if i == view.committed.get(p) {
        return Ok(false);
    }
    if !interactive {
        return Err(
            Error::input("VERSION_REQUIRED", "Choose --staged or --worktree")
                .data(json!({"path":p,"versions":view.item(p)})),
        );
    }
    let changes = team.git(&[
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--",
        p,
    ])?;
    eprintln!(
        "Changes after staging {}:\n{}",
        crate::output::text(p),
        crate::output::text(&changes)
    );
    match prompt("Use 'staged' to omit later edits or 'worktree' to include them:")?.as_str() {
        "staged" => Ok(true),
        "worktree" => Ok(false),
        _ => Err(cancelled()),
    }
}
impl Team<'_> {
    pub(super) fn valid_tree(&self, tree: &Tree) -> Result<()> {
        self.repository().valid_tree(tree)
    }
    fn item(&self, v: &View, p: &str, staged: bool) -> Result<Option<Item>> {
        let from = if staged { &v.index } else { &v.work };
        let entry = from.get(p);
        let old = v.team.get(p);
        if entry == old {
            return Ok(None);
        }
        let mut size = 0;
        let mut wire = json!({"path":p});
        if let Some(e) = entry {
            wire["mode"] = json!(e.mode);
            if old.is_some_and(|o| o.oid == e.oid) {
                wire["sha"] = json!(e.oid);
            } else {
                let bytes = if staged || v.index.get(p) == entry {
                    self.contents(e)?
                } else {
                    let bytes = fs::read(entry_path(self.root, p)?)?;
                    if self.store_blob(&bytes)? != e.oid {
                        return Err(git::collision(p));
                    }
                    bytes
                };
                size = bytes.len();
                if let Ok(s) = std::str::from_utf8(&bytes)
                    && !s.contains('\0')
                {
                    wire["content"] = json!(s);
                } else {
                    wire["base64"] = json!(STANDARD.encode(bytes));
                }
            }
        } else {
            wire["sha"] = Value::Null;
        }
        let source = if entry == v.committed.get(p) {
            "committed"
        } else if staged {
            "staged"
        } else {
            "worktree"
        };
        Ok(Some(Item {
            path: p.into(),
            committed: v.committed.get(p).cloned(),
            index: v.index.get(p).cloned(),
            work: v.work.get(p).cloned(),
            selected: entry.cloned(),
            source: source.into(),
            wire,
            bytes: size,
        }))
    }
    fn preview(&self, m: &ArgMatches, interactive: bool) -> Result<Option<Preview>> {
        let branch = self.managed()?;
        let mut filters = view::paths(m)?;
        let v = self.view(&filters, None)?;
        let eligible = v.paths(&filters);
        let apply = m.get_flag("apply");
        if filters.is_empty() && !m.get_flag("all") {
            if !interactive || apply {
                return Err(Error::input(
                    "SELECTION_REQUIRED",
                    "Name files or directories to share new paths. Use --all for default and previously shared files.",
                )
                .data(json!({"candidates":eligible})));
            }
            if !eligible.is_empty() {
                filters = choose(&eligible)?;
            }
        }
        if !interactive && !apply && !m.get_flag("review") && !m.get_flag("dry-run") {
            return Err(Error::input(
                "PREVIEW_REQUIRED",
                "Use --apply to publish, --dry-run to inspect or --review to decide later.",
            ));
        }
        let message = m
            .get_one::<String>("message")
            .map_or("Update shared resources", String::as_str)
            .to_owned();
        validate_message(&message)?;
        for path in &filters {
            if !eligible.iter().any(|p| view::within(p, path))
                && !v.team.keys().any(|p| view::within(p, path))
            {
                return Err(invalid(
                    "Unknown shared path. Check the path relative to the workspace.",
                )
                .data(json!({"path":path})));
            }
        }
        let mut candidate = v.team.clone();
        let mut changes = vec![];
        let mut remaining = Vec::new();
        for p in eligible {
            if filters.is_empty() || filters.iter().any(|f| view::within(p, f)) {
                let staged = select_source(self, &v, p, m, interactive)?;
                if let Some(item) = self.item(&v, p, staged)? {
                    if item.work != item.selected
                        || item.index != item.selected && item.index != item.committed
                    {
                        remaining.push(p.clone());
                    }
                    git::set(&mut candidate, p, item.selected.as_ref());
                    changes.push(item);
                    continue;
                }
            }
            remaining.push(p.clone());
        }
        if changes.is_empty() {
            return Ok(None);
        }
        let mut warnings = review_warnings(&changes, &remaining);
        // A later publication can put a tracked file under an existing alias.
        if let Some(entry) = candidate.get(super::mappings::CONFIG) {
            super::mappings::parse(&self.contents(entry)?, &candidate)?;
        }
        if changes
            .iter()
            .any(|item| item.path == super::mappings::CONFIG)
        {
            warnings.insert("Team init and sync create local file and directory links. Removing a mapping keeps existing links.".into());
        }
        let skill_impact =
            super::impact::validate(self, &v, &candidate, &changes, &remaining, &mut warnings)?;
        let author = match crate::runtime::git_author(self.root) {
            Ok(author) => Some(author),
            Err(e) if m.get_flag("dry-run") && e.code == "GIT_AUTHOR_REQUIRED" => {
                warnings.insert(e.message);
                None
            }
            Err(e) => return Err(e),
        };
        let expected_tree = self.write_tree(&v.base, &v.team, &candidate)?;
        let patch = self.patch(&v.base, &expected_tree)?;
        Ok(Some(Preview {
            format: 1,
            binding: self.binding()?,
            branch,
            base: v.base,
            head: v.head,
            changes,
            expected_tree,
            message,
            author,
            patch,
            remaining,
            warnings: warnings.into_iter().collect(),
            skill_impact: Some(skill_impact),
        }))
    }
    pub(super) fn preview_blockers(&self) -> Result<Vec<Error>> {
        let mut blockers = Vec::new();
        if self.state.join("adoption.json").try_exists()? || self.unaligned()?.is_some() {
            blockers.push(conflict(
                "ALIGNMENT_REQUIRED",
                "Finish local alignment with th sync first",
            ));
        }
        for request in self.requests()? {
            if request.pending() {
                blockers.push(request.unresolved());
            }
        }
        Ok(blockers)
    }
    fn ready_to_preview(&self) -> Result<()> {
        self.preview_blockers()?
            .into_iter()
            .next()
            .map_or(Ok(()), Err)
    }
    pub(super) fn publish(&self, m: &ArgMatches, interactive: bool) -> Result<Value> {
        if let Some(id) = m.get_one::<String>("confirm") {
            return self.confirm(id);
        }
        self.ready_to_preview()?;
        crate::review::check(&self.state, true)?;
        let dry = m.get_flag("dry-run");
        let apply = m.get_flag("apply");
        let save_review = m.get_flag("review");
        let Some(mut preview) = self.preview(m, interactive && !apply)? else {
            // No upload will reach the service to check publishing rights.
            if !dry && !save_review {
                let account = crate::identity::verified(&self.connection.record)?;
                if !matches!(account["role"].as_str(), Some("owner" | "editor")) {
                    return Err(Error::new(
                        3,
                        "TEAM_ACCESS_REQUIRED",
                        "Publishing requires an Editor or Owner. Check th whoami.",
                    ));
                }
            }
            return Ok(json!({"changed":false}));
        };
        if dry {
            return Ok(preview.details(self, preview.encoded_bytes()?));
        }
        loop {
            let id = preview.id()?;
            let path = self.state.join(format!("{id}.json"));
            if path.is_symlink() || path.try_exists()? {
                self.frozen(&id)?;
            }
            if self.state.join(format!("req-{id}.json")).try_exists()? {
                return Err(conflict(
                    "REVIEW_USED",
                    "This publication already has a request. Run th status to check the result.",
                ));
            }
            if save_review {
                self.save(&format!("{id}.json"), &preview)?;
                return preview.review(self, &id);
            }
            let bytes = preview.encoded_bytes()?;
            if bytes > MAX_PUBLICATION_BYTES {
                return Err(too_large(None, bytes));
            }
            if !apply {
                eprint!(
                    "{}",
                    crate::output::publication(&preview.details(self, bytes))
                );
                match prompt("Publish these changes? [y/N, e to edit message]")?
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "y" | "yes" => (),
                    "e" => {
                        let message = prompt("New message (Enter keeps the current message):")?;
                        if !message.is_empty() {
                            validate_message(&message)?;
                            preview.message = message;
                        }
                        continue;
                    }
                    _ => return Err(cancelled()),
                }
            }
            // Recovery uses the same frozen content for all three entry points.
            self.save(&format!("{id}.json"), &preview)?;
            return self.confirm(&id);
        }
    }

    pub(super) fn frozen(&self, id: &str) -> Result<Preview> {
        if !valid_id(id) {
            return Err(invalid("Invalid preview ID"));
        }
        let path = self.state.join(format!("{id}.json"));
        if path.is_symlink() || !path.is_file() {
            return Err(invalid("Preview not found in this workspace"));
        }
        crate::review::check(&path, false)?;
        let p: Preview = super::record(&path)?;
        if p.format != 1
            || p.id()? != id
            || p.binding != self.binding()?
            || p.changes.is_empty()
            || p.changes
                .iter()
                .any(|item| !shared(&item.path) || item.wire["path"] != item.path)
        {
            return Err(invalid(
                "The snapshot, account or workspace changed. Preserve the original and check status.",
            ));
        }
        Ok(p)
    }
    pub(super) fn inspect(&self, id: &str) -> Result<Value> {
        self.frozen(id)?.review(self, id)
    }
    pub(super) fn preview_ids(&self) -> Result<Vec<String>> {
        let mut ids = vec![];
        for e in fs::read_dir(&self.state)? {
            let name = e?.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .filter(|s| valid_id(s))
                && !self.state.join(format!("req-{id}.json")).try_exists()?
            {
                ids.push(id.to_owned());
            }
        }
        ids.sort();
        Ok(ids)
    }
    pub(super) fn requests(&self) -> Result<Vec<Submission>> {
        let mut requests = Vec::new();
        let binding = self.binding()?;
        for e in fs::read_dir(&self.state)? {
            let e = e?;
            let name = e.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|n| n.strip_prefix("req-"))
                .and_then(|n| n.strip_suffix(".json"))
            {
                if !e.file_type()?.is_file() || !valid_id(id) {
                    return Err(invalid("Unexpected request record"));
                }
                let r: Submission = super::record(&e.path())?;
                if r.binding != binding
                    || !matches!(
                        r.status.as_str(),
                        "pending" | "confirmed" | "conflict" | "rejected"
                    )
                    || (r.status == "confirmed") != r.commit.is_some()
                {
                    return Err(invalid(
                        "Inconsistent request status or changed member identity",
                    ));
                }
                if r.preview_id != id || Uuid::parse_str(&r.request_id).is_err() {
                    return Err(invalid("Invalid request record"));
                }
                requests.push(r);
            }
        }
        requests.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        Ok(requests)
    }
    pub(super) fn unaligned(&self) -> Result<Option<(Preview, String)>> {
        let base = self.reference(BASE)?;
        for request in self.requests()? {
            if let Some(commit) = request.commit
                && (Some(&request.base) == base.as_ref()
                    || Some(&commit) == base.as_ref() && self.adopting_from(&request.base)?)
            {
                return Ok(Some((
                    self.frozen(&request.preview_id)?,
                    oid(&commit)?.to_owned(),
                )));
            }
        }
        Ok(None)
    }
    fn needs_alignment(&self, r: &Submission) -> Result<bool> {
        Ok(r.commit.is_some()
            && (self.reference(BASE)?.as_ref() == Some(&r.base) || self.adopting_from(&r.base)?))
    }
    pub(super) fn lookup(&self, id: &str) -> Result<Value> {
        let mut r = self
            .requests()?
            .into_iter()
            .find(|r| r.request_id == id)
            .ok_or_else(|| invalid("Unknown request ID"))?;
        if r.pending() {
            self.recover(&mut r)?;
        }
        let mut result = r.summary();
        result["alignment_pending"] = json!(self.needs_alignment(&r)?);
        Ok(result)
    }
    pub(super) fn recover(&self, r: &mut Submission) -> Result<()> {
        let p = self.frozen(&r.preview_id)?;
        if p.base != r.base || p.expected_tree != r.tree {
            return Err(invalid("Submission does not match the frozen preview"));
        }
        let start = Instant::now();
        let mut restarted = false;
        for _ in 0..16 {
            let mut payload = r.payload(&p, true);
            if let Some(cursor) = &r.continuation {
                payload["continuation"] = json!(cursor);
            }
            let (code, data) = self.api("publishes/lookup", Some(&payload))?;
            if matches!(code, 400 | 413 | 422) {
                // A rejected continuation is not evidence about the original write.
                if !restarted && r.continuation.take().is_some() {
                    restarted = true;
                    r.save(self)?;
                    continue;
                }
                return Err(r.unresolved());
            }
            apply_receipt(r, code, &data)?;
            r.save(self)?;
            if !r.pending() || r.continuation.is_none() || start.elapsed() > Duration::from_secs(40)
            {
                break;
            }
        }
        Ok(())
    }
    fn prepare_submission(&self, id: &str, p: &Preview) -> Result<(Submission, bool)> {
        let requests = self.requests()?;
        let previous = requests.into_iter().find(|r| r.preview_id == id);
        let first_attempt = previous.is_none();
        let r = if let Some(mut r) = previous {
            if r.base != p.base || r.tree != p.expected_tree {
                return Err(invalid("Submission differs from the frozen preview"));
            }
            if r.pending() {
                self.recover(&mut r)?;
            }
            if !r.pending() {
                return Err(conflict(
                    "REVIEW_USED",
                    "The original request is resolved. Check status and sync.",
                )
                .data(r.summary()));
            }
            if r.reason.as_deref() != Some("base_current") {
                return Err(r.unresolved());
            }
            r
        } else {
            if let Some(old) = self.requests()?.into_iter().find(Submission::pending) {
                return Err(old.unresolved());
            }
            validate_message(&p.message)?;
            Submission {
                format: 1,
                binding: self.binding()?,
                preview_id: id.into(),
                request_id: Uuid::new_v4().to_string(),
                base: p.base.clone(),
                tree: p.expected_tree.clone(),
                status: "pending".into(),
                commit: None,
                continuation: None,
                reason: None,
                author: if p.author.is_none() {
                    Some(crate::runtime::git_author(self.root)?)
                } else {
                    None
                },
                team_account_name: Some(self.team_account_name()?.to_owned()),
            }
        };
        Ok((r, first_attempt))
    }

    fn confirm(&self, id: &str) -> Result<Value> {
        crate::review::check(&self.state, true)?;
        let p = self.frozen(id)?;
        let preview_bytes = p.encoded_bytes()?;
        if preview_bytes > MAX_PUBLICATION_BYTES {
            return Err(too_large(Some(id), preview_bytes));
        }
        let (mut r, first_attempt) = self.prepare_submission(id, &p)?;
        if r.pending() {
            if self.state.join("adoption.json").try_exists()? || self.unaligned()?.is_some() {
                return Err(conflict(
                    "ALIGNMENT_REQUIRED",
                    "Finish local alignment with th sync first",
                ));
            }
            let payload = r.payload(&p, false);
            let bytes = serde_json::to_vec(&payload)?.len();
            if bytes > MAX_PUBLICATION_BYTES {
                return Err(too_large(Some(id), bytes));
            }
            if self.managed()? != p.branch
                || self.reference(BASE)?.as_ref() != Some(&p.base)
                || self.remote()?.head != p.base
            {
                return Err(conflict(
                    "TEAM_VERSION_CHANGED",
                    "The team version changed. Run th sync, then check your changes before publishing.",
                ).data(json!({"paths": p.paths()})));
            }
            r.reason = None;
            r.save(self)?;
            let response = self.api("publishes", Some(&payload));
            match response {
                Ok((code, data)) => {
                    apply_receipt(&mut r, code, &data).map_err(|_| r.unresolved())?;
                    r.save(self)?;
                }
                Err(e) if e.exit == 3 => {
                    if first_attempt {
                        r.status = "rejected".into();
                        r.reason = Some("access_denied".into());
                        r.save(self)?;
                    }
                    return Err(e.data(r.summary()));
                }
                Err(_) => return Err(r.unresolved()),
            }
        }
        if r.status == "conflict" {
            let mut details = r.summary();
            details["paths"] = json!(p.paths());
            return Err(conflict(
                "TEAM_VERSION_CHANGED",
                "The team version changed. Run th sync and check your changes before publishing.",
            )
            .data(details));
        }
        if r.status == "rejected" {
            return Err(
                invalid("Publication rejected. Inspect the frozen selection.").data(r.summary()),
            );
        }
        let Some(commit) = &r.commit else {
            return Err(r.unresolved());
        };
        let mut result = r.summary();
        if self.needs_alignment(&r)? {
            match self.align(&p, commit) {
                Ok(local) => result["alignment"] = local,
                Err(e) => {
                    result["alignment_pending"] = json!(true);
                    result["blocker"] = e.response();
                    return Err(Error::new(
                        6,
                        "ALIGNMENT_PENDING",
                        "Published successfully. Resume local alignment with th sync.",
                    )
                    .data(result));
                }
            }
        }
        Ok(result)
    }
    fn align(&self, p: &Preview, commit: &str) -> Result<Value> {
        if self.state.join("adoption.json").try_exists()? {
            return Err(conflict(
                "ALIGNMENT_REQUIRED",
                "Resume the interrupted adoption with th sync first",
            ));
        }
        let remote = self.remote()?;
        self.download(&remote)?;
        if !self.ancestor(commit, &remote.head)? {
            return Err(invalid("Receipt is outside official history"));
        }
        self.adopt(commit, Some((p, commit)))
    }
}
fn valid_id(id: &str) -> bool {
    id.strip_prefix("p_")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}
fn apply_receipt(r: &mut Submission, code: u16, data: &Value) -> Result<()> {
    r.reason = None;
    r.continuation = None;
    match code {
        200 | 201 if data["request_id"] == r.request_id && data["tree"] == r.tree => {
            r.commit = Some(oid(data["commit"].as_str().unwrap_or(""))?.into());
            r.status = "confirmed".into();
        }
        202 if data["request_id"] == r.request_id => {
            r.continuation = data["continuation"].as_str().map(str::to_owned);
            r.reason = data["reason"].as_str().map(str::to_owned);
            if r.reason.as_deref() == Some("base_current") && data["head"] != r.base {
                return Err(r.unresolved());
            }
        }
        409 if data["name"] == "team_version_changed"
            && data["data"]["request_id"] == r.request_id =>
        {
            r.status = "conflict".into();
        }
        400 | 413 | 422 => {
            r.status = "rejected".into();
            r.reason = Some(format!("HTTP {code}"));
        }
        _ => return Err(r.unresolved()),
    }
    Ok(())
}

impl git::Repository<'_> {
    pub(super) fn valid_tree(&self, tree: &Tree) -> Result<()> {
        self.validate_and_visit(tree, |_, _| {})
    }

    pub(super) fn validate_and_visit(
        &self,
        tree: &Tree,
        mut skill: impl FnMut(&str, &str),
    ) -> Result<()> {
        th_resources::layout(tree.iter().map(|(p, e)| (p.as_str(), e.mode.as_str()))).map_err(
            |error| {
                let (reason, path) = match error {
                    th_resources::Violation::Scope(path) => ("Invalid team resource", path),
                    th_resources::Violation::Structure(path) => (
                        "Check mode, path collisions and complete Skill packages",
                        path,
                    ),
                };
                invalid(reason).data(json!({"path":path}))
            },
        )?;
        for (path, e) in tree {
            if let Some(metadata) = th_resources::metadata(path) {
                let bytes = self.contents(e)?;
                if !metadata.valid(&bytes) {
                    return Err(invalid("Check repository catalog or Skill metadata")
                        .data(json!({"path":path})));
                }
                if let th_resources::Metadata::Skill(name) = metadata {
                    // The metadata validator has already established UTF-8.
                    skill(
                        name,
                        std::str::from_utf8(&bytes).expect("valid Skill metadata"),
                    );
                }
            }
        }
        Ok(())
    }
}
