use super::{
    ArgMatches, Error, Result, Team, Value,
    git::{self, BASE, Entry, PUBLISHED, Tree, VERIFIED, entry_path, oid, shared},
    invalid,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

pub(super) struct View {
    pub base: String,
    pub head: String,
    pub team: Tree,
    pub committed: Tree,
    pub index: Tree,
    pub work: Tree,
    frozen: BTreeMap<String, Value>,
}
pub(super) fn paths(m: &ArgMatches) -> Result<Vec<String>> {
    m.get_many::<String>("paths")
        .into_iter()
        .flatten()
        .map(|v| {
            let p = v.strip_prefix("./").unwrap_or(v).trim_end_matches('/');
            if !th_resources::selectable(p) {
                return Err(Error::input(
                    "PATH_NOT_SHARED",
                    "Choose a workspace-relative path outside .local/, repositories/ and Git metadata.",
                )
                .data(json!({"path":v})));
            }
            Ok(p.to_owned())
        })
        .collect()
}
pub(super) fn within(p: &str, prefix: &str) -> bool {
    p == prefix
        || p.strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with('/'))
}
pub(super) fn kind(old: Option<&Entry>, new: Option<&Entry>) -> &'static str {
    if new.is_none() {
        "deleted"
    } else if old.is_none() {
        "added"
    } else if old == new {
        "unchanged"
    } else {
        "modified"
    }
}
impl View {
    pub(super) fn changed(&self, path: &str) -> bool {
        [&self.committed, &self.index, &self.work]
            .iter()
            .any(|tree| tree.get(path) != self.team.get(path))
    }
    pub(super) fn incoming<'a>(&'a self, target: &'a Tree) -> impl Iterator<Item = &'a String> {
        target
            .keys()
            .chain(self.team.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|p| target.get(*p) != self.team.get(*p))
    }
    pub fn paths(&self, filters: &[String]) -> Vec<&String> {
        self.team
            .keys()
            .chain(self.committed.keys())
            .chain(self.index.keys())
            .chain(self.work.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|p| {
                shared(p)
                    && (self.team.contains_key(*p)
                        || th_resources::default_paths().any(|root| within(p, root))
                        || filters.iter().any(|root| within(p, root)))
                    && self.changed(p)
            })
            .collect()
    }
    pub fn item(&self, p: &str) -> Value {
        json!({"path":p,"committed":self.committed.get(p),"index":self.index.get(p),"working":self.work.get(p),"base":self.team.get(p),
        "change":kind(self.team.get(p),self.work.get(p)),
        "staged":self.committed.get(p)!=self.index.get(p),
        "unstaged":self.index.get(p)!=self.work.get(p),"untracked":!self.index.contains_key(p)&&self.work.contains_key(p)})
    }
}
impl Team<'_> {
    pub(super) fn view(&self, filters: &[String], incoming: Option<&Tree>) -> Result<View> {
        let base = self
            .reference(BASE)?
            .ok_or_else(|| invalid("Complete initialization with th sync"))?;
        let head = self
            .reference("HEAD")?
            .ok_or_else(|| invalid("Missing HEAD"))?;
        let team = self.entries(Some(&base))?;
        let committed = self.entries(Some(&head))?;
        let index = self.entries(None)?;
        let known = team.keys().chain(incoming.into_iter().flat_map(Tree::keys));
        let work = self.work(filters, known)?;
        Ok(View {
            base,
            head,
            team,
            committed,
            index,
            work,
            frozen: BTreeMap::new(),
        })
    }
    pub(super) fn status(&self, m: &ArgMatches) -> Result<Value> {
        if let Some(id) = m.get_one::<String>("preview") {
            return self.inspect(id);
        }
        if let Some(id) = m.get_one::<String>("request") {
            return self.lookup(id);
        }
        let mut notices = Vec::new();
        for mut record in self.requests()? {
            if record.pending() {
                match self.recover(&mut record) {
                    Ok(()) if record.status == "conflict" => {
                        let preview = self.frozen(&record.preview_id)?;
                        notices.push(json!({
                            "request_id":record.request_id,
                            "code":"TEAM_VERSION_CHANGED",
                            "paths":preview.paths()
                        }));
                    }
                    Ok(()) => {}
                    Err(e) => notices.push(json!({"request_id":record.request_id,"code":e.code})),
                }
            }
        }
        let requests = self
            .requests()?
            .iter()
            .map(super::publish::Submission::summary)
            .collect::<Vec<_>>();
        let mut data = json!({"base":self.reference(BASE)?,"published":self.reference(PUBLISHED)?,"downloaded":self.reference(PUBLISHED)?,
            "head":self.reference("HEAD")?,"verified":self.reference(VERIFIED)?,"last_verified":self.saved_target()?,
            "adoption_pending":self.state.join("adoption.json").try_exists()?,"previews":self.preview_ids()?,
            "requests":requests,"notices":notices,"agent_entry":self.root.join("AGENTS.md").is_file(),"skills":self.root.join(".agents/skills").is_dir()});
        match self.remote() {
            Ok(target) => data["latest"] = json!(target.head),
            Err(e) => data["remote_error"] = json!(e.code),
        }
        if data["base"].is_null() {
            return Ok(data);
        }
        let mut view = self.view(&[], None)?;
        if let Some(id) = self.apply_receipt(&mut view)? {
            data["alignment_pending"] = json!(id);
        }
        let page = crate::page(
            m,
            view.paths(&[]).into_iter().map(|p| view.item(p)).collect(),
        )?;
        for (key, v) in page.as_object().into_iter().flatten() {
            data[key] = v.clone();
        }
        Ok(data)
    }
    // Compare outgoing changes with the confirmed publication even if
    // downloading its Git commit has not yet succeeded.
    fn apply_receipt(&self, view: &mut View) -> Result<Option<String>> {
        if let Some((s, id)) = self.unaligned()? {
            for mut item in s.changes {
                // Git may already have pruned unreferenced preview blobs.
                // Mode-only edits reuse an object reachable from the base.
                if let Some(e) = &item.selected
                    && item.wire.get("sha").is_none()
                {
                    let text = if item.bytes <= 256 * 1024 {
                        item.wire["content"].take()
                    } else {
                        Value::Null
                    };
                    view.frozen.insert(e.oid.clone(), text);
                }
                if !view.team.contains_key(&item.path) {
                    let work = git::work_entry(self.root, &item.path)?;
                    git::set(&mut view.work, &item.path, work.as_ref());
                }
                git::set(&mut view.team, &item.path, item.selected.as_ref());
                if view.committed.get(&item.path) == item.committed.as_ref() {
                    git::set(&mut view.committed, &item.path, item.selected.as_ref());
                }
                if view.index.get(&item.path) == item.index.as_ref() && item.index == item.committed
                {
                    git::set(&mut view.index, &item.path, item.selected.as_ref());
                }
            }
            return Ok(Some(id));
        }
        Ok(None)
    }
    pub(super) fn diff(&self, m: &ArgMatches) -> Result<Value> {
        let filters = paths(m)?;
        let matching = |p: &str| filters.is_empty() || filters.iter().any(|f| within(p, f));
        if m.get_flag("incoming") {
            let target = self
                .reference(PUBLISHED)?
                .ok_or_else(|| invalid("Fetch with th sync --fetch-only"))?;
            let tree = self.entries(Some(&target))?;
            let view = self.view(&[], Some(&tree))?;
            let mut rows = Vec::new();
            for p in view.incoming(&tree).filter(|p| matching(p)) {
                let mut row = view.item(p);
                row["incoming"] = json!(tree.get(p));
                row["change"] = json!(kind(view.team.get(p), tree.get(p)));
                row["local_overlap"] = json!(view.changed(p));
                rows.push(row);
            }
            let mut result = crate::page(m, rows)?;
            result["target"] = json!(target);
            result["base"] = json!(view.base);
            result["patch"] = json!(self.filtered_patch(&view.base, &target, &result)?);
            return Ok(result);
        }
        let mut view = self.view(&filters, None)?;
        let pending = self.apply_receipt(&mut view)?;
        let mut result = crate::page(
            m,
            view.paths(&filters)
                .into_iter()
                .filter(|p| matching(p))
                .map(|p| view.item(p))
                .collect(),
        )?;
        result["base"] = json!(view.base);
        if let Some(id) = pending {
            result["alignment_pending"] = json!(id);
        }
        for row in result["items"].as_array_mut().into_iter().flatten() {
            let p = row["path"].as_str().unwrap_or("").to_owned();
            for (name, tree) in [
                ("base", &view.team),
                ("committed", &view.committed),
                ("index", &view.index),
                ("working", &view.work),
            ] {
                if let Some(entry) = tree.get(&p) {
                    if name != "working"
                        && let Some(text) = view.frozen.get(&entry.oid)
                    {
                        row[name]["text"] = text.clone();
                        continue;
                    }
                    let data = if name == "working" {
                        fs::read(entry_path(self.root, &p)?)?
                    } else {
                        self.contents(entry)?
                    };
                    row[name]["text"] = if data.len() <= 256 * 1024 && !data.contains(&0) {
                        json!(String::from_utf8(data).ok())
                    } else {
                        Value::Null
                    };
                }
            }
        }
        Ok(result)
    }
    fn filtered_patch(&self, from: &str, to: &str, page: &Value) -> Result<String> {
        let mut command = self.command(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            oid(from)?,
            oid(to)?,
            "--",
        ]);
        let mut count = 0;
        for entry in page["items"].as_array().into_iter().flatten() {
            command.arg(
                entry["path"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing path"))?,
            );
            count += 1;
        }
        if count == 0 {
            return Ok(String::new());
        }
        Ok(String::from_utf8_lossy(&git::checked(&mut command)?).into_owned())
    }
}
