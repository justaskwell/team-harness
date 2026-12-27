//! One workspace lock covers local state and Git transactions. Team requests
//! always use the registered connection, never an endpoint from the checkout.
mod adopt;
mod git;
mod impact;
mod mappings;
mod publish;
mod transport;
mod view;
use crate::{Error, Result};
use clap::ArgMatches;
use git::{BASE, PUBLISHED, VERIFIED, oid};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const PERSONAL_HISTORY: &str = "When aligning with the team version, th keeps the old HEAD under a recovery ref and folds any remaining committed changes into one new personal commit. Personal commit IDs and messages can change.";

struct Team<'a> {
    root: &'a Path,
    state: PathBuf,
    scratch_objects: Option<tempfile::TempDir>,
    connection: &'a crate::workspace::TeamConnection,
    session: std::cell::OnceCell<transport::Session>,
}

// Sorted order preserves the exact v0.2 preview digest.
#[derive(serde::Deserialize, Serialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
struct OperationBinding {
    account_id: String,
    connection_id: String,
    local_id: String,
    server: String,
    workspace_id: String,
}

fn record<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    if !path.symlink_metadata()?.is_file() {
        return Err(invalid("Expected a regular operation record"));
    }
    let value: Value = serde_json::from_slice(&fs::read(path)?)?;
    if value["format"] != 1 {
        return Err(conflict(
            "INCOMPATIBLE_RECORD",
            "Use a compatible client to inspect pending work before changing it.",
        ));
    }
    Ok(serde_json::from_value(value)?)
}
fn invalid(msg: &str) -> Error {
    Error::input("INVALID_RESOURCE", msg)
}
fn conflict(code: &str, msg: &str) -> Error {
    Error::new(4, code, msg)
}

// Caller holds the checkout lock and separately enforces retention and ownership.
pub fn expired_candidates(w: &crate::Workspace) -> Result<Vec<PathBuf>> {
    let state = crate::workspace::state(&w.root);
    if w.binding.mode != "team" || state.join("adoption.json").try_exists()? {
        return Ok(Vec::new());
    }
    let connection = w.team()?;
    let t = Team {
        session: std::cell::OnceCell::new(),
        scratch_objects: None,
        root: &w.root,
        state,
        connection: &connection,
    };
    t.requests()?;
    t.preview_ids()?
        .into_iter()
        .map(|id| {
            t.frozen(&id)?;
            Ok(t.state.join(format!("{id}.json")))
        })
        .collect()
}

pub fn publication_blockers(w: &crate::workspace::Workspace) -> Result<Vec<Error>> {
    let _lock = w.read_locked()?;
    let connection = w.team()?;
    let team = Team {
        session: std::cell::OnceCell::new(),
        scratch_objects: None,
        root: &w.root,
        connection: &connection,
        state: crate::workspace::state(&w.root),
    };
    team.preview_blockers()
}

pub fn run(
    op: &str,
    m: &ArgMatches,
    root: &Path,
    connection: &crate::workspace::TeamConnection,
    interactive: bool,
) -> Result<Value> {
    let mut ctx = Team {
        session: std::cell::OnceCell::new(),
        scratch_objects: None,
        root,
        connection,
        state: crate::workspace::state(root),
    };
    if op == "publish" && m.get_flag("dry-run") {
        ctx.use_scratch_objects()?;
    }
    match op {
        "init" | "sync" => {
            let updating = op == "init" || (!m.get_flag("dry-run") && !m.get_flag("fetch-only"));
            let secrets = updating.then(|| {
                crate::secrets::refresh(&connection.record, false, || ctx.session_token())
            });
            let mut result = ctx.sync(m, op == "init");
            if updating
                && let Ok(v) = &mut result
                && let Some(id) = v["adopted"].as_str()
            {
                let report = ctx.apply_mappings(id);
                mappings::attach(v, report);
            }
            if let Some(report) = secrets {
                let report = crate::secrets::after_sync(&connection.record, report);
                match &mut result {
                    Ok(v) => v["secrets"] = report,
                    Err(e) if e.data.is_null() || e.data.is_object() => e.data["secrets"] = report,
                    Err(_) => {}
                }
            }
            result
        }
        "status" => ctx.status(m),
        "diff" => ctx.diff(m),
        "publish" => ctx.publish(m, interactive),
        _ => Err(invalid("Unknown team operation")),
    }
}

impl Team<'_> {
    fn save_bytes(&self, name: &str, data: &[u8]) -> Result<()> {
        crate::workspace::write(&self.state.join(name), data)
    }
    fn save(&self, name: &str, data: &impl Serialize) -> Result<()> {
        self.save_bytes(name, &serde_json::to_vec(data)?)
    }
    fn workspace(&self) -> &str {
        &self.connection.workspace_id
    }
    fn binding(&self) -> Result<OperationBinding> {
        let workspace = crate::workspace::read_binding(self.root)?;
        let c = self.connection;
        if workspace.connection_id.as_ref() != Some(&c.connection_id) {
            return Err(invalid("Check workspace identity"));
        }
        Ok(OperationBinding {
            local_id: workspace.local_id,
            account_id: c.account_id.clone(),
            connection_id: c.connection_id.clone(),
            workspace_id: c.workspace_id.clone(),
            server: c.server.clone(),
        })
    }
    fn preview_checkout(&self, info: &mut Value, target: &str) -> Result<()> {
        let incoming = self.entries(Some(target))?;
        let view = self.view(&[], Some(&incoming))?;
        mappings::attach(info, self.mapping_report(&incoming, Some(&view.team)));
        let overlap: Vec<_> = view
            .incoming(&incoming)
            .filter(|p| view.changed(p))
            .collect();
        info["local_overlap"] = json!(overlap);
        Ok(())
    }

    fn sync(&self, m: &ArgMatches, init: bool) -> Result<Value> {
        let base = self.reference(BASE)?;
        let published = self.reference(PUBLISHED)?;
        let adoption = self.state.join("adoption.json");
        let unfinished = adoption.try_exists()?;
        if init && base.is_some() && !unfinished {
            return Ok(json!({"adopted":base,"downloaded":published,"changed":false}));
        }
        if !init && m.get_flag("dry-run") {
            let target = self.remote();
            let known = target
                .as_ref()
                .is_ok_and(|t| Some(&t.head) == published.as_ref());
            let head = self.reference("HEAD")?;
            let personal = head.is_some() && head != base;
            let incoming = target
                .as_ref()
                .is_ok_and(|t| Some(&t.head) != base.as_ref());
            let mut info = json!({
                "base": base, "head": head, "has_personal_commits": personal,
                "target": target.as_ref().ok().map(|v| &v.head), "downloaded": published,
                "verified": self.reference(VERIFIED)?, "differences_known": known,
                "adoption_pending": unfinished,
                "would_adopt": known.then_some(unfinished || base != published),
            });
            if personal && incoming {
                info["warnings"] = json!([PERSONAL_HISTORY]);
            }
            if let Err(err) = target {
                info["remote_error"] = json!(err.code);
            }
            if known && let (Some(a), Some(b)) = (&base, &published) {
                info["incoming"] = json!(self.patch(a, b)?);
                self.preview_checkout(&mut info, b)?;
            }
            return Ok(info);
        }
        // Check the state format before even advancing a download checkpoint.
        self.requests()?;
        if unfinished {
            record::<Value>(&adoption)?;
        }
        let reviewed = (!init).then(|| m.get_one::<String>("to")).flatten();
        if reviewed.is_some() && unfinished {
            return Err(conflict(
                "ALIGNMENT_REQUIRED",
                "Resume the interrupted adoption with th sync first",
            ));
        }
        let remote = self.remote()?;
        let fetch_only = !init && m.get_flag("fetch-only");
        if !fetch_only && let Some(mut resumed) = self.resume_adoption()? {
            resumed["target"] = resumed["adopted"].clone();
            resumed["downloaded"] = json!(published);
            resumed["latest"] = json!(remote.head);
            return Ok(resumed);
        }
        let target = if let Some(id) = reviewed {
            self.reviewed(oid(id)?, published.as_deref(), base.as_deref())?;
            id.clone()
        } else {
            self.download(&remote)?;
            if fetch_only {
                let review = json!({
                    "format": 1, "target": remote.head,
                    "binding": self.binding()?, "fingerprint": self.fingerprint(&remote.head)?
                });
                self.save(&format!("review-{}.json", remote.head), &review)?;
                return Ok(json!({"target":remote.head,"downloaded":remote.head,"adopted":base}));
            }
            remote.head.clone()
        };
        for mut request in self.requests()? {
            if request.pending() {
                self.recover(&mut request)?;
                if request.pending() && base.as_ref() != Some(&target) {
                    return Err(Error::new(
                        5,
                        "RECEIPT_PENDING",
                        "Publication unconfirmed. Run th status before updating the workspace.",
                    )
                    .data(request.summary()));
                }
            }
        }
        let receipt = self.unaligned()?;
        let mut result = self.adopt(&target, receipt.as_ref().map(|(p, id)| (p, id.as_str())))?;
        result["target"] = json!(target);
        result["downloaded"] = json!(self.reference(PUBLISHED)?);
        result["latest"] = if reviewed.is_some() || result["changed"] == true {
            self.remote()
                .map_or_else(|_| json!(remote.head), |v| json!(v.head))
        } else {
            json!(remote.head)
        };
        Ok(result)
    }
    fn reviewed(&self, id: &str, published: Option<&str>, base: Option<&str>) -> Result<()> {
        let Some(last) = published else {
            return Err(invalid("Run th sync --fetch-only first"));
        };
        let path = self.state.join(format!("review-{id}.json"));
        if !path.try_exists()? {
            return Err(invalid("Use a commit returned by th sync --fetch-only"));
        }
        let review: Value = record(&path)?;
        if review["target"] != id
            || review["binding"] != json!(self.binding()?)
            || !self.ancestor(id, last)?
            || !self.ancestor(
                base.ok_or_else(|| invalid("Workspace is not initialized"))?,
                id,
            )?
            || review["fingerprint"] != self.fingerprint(id)?
        {
            return Err(conflict(
                "REVIEW_CHANGED",
                "Review the latest differences and local work before adoption.",
            ));
        }
        Ok(())
    }
}

pub fn check_seed(root: &Path, head: &str) -> Result<()> {
    let team = git::Repository {
        root,
        objects: None,
    };
    if team.git(&["rev-parse", "--is-shallow-repository"])? != "false"
        || team.reference("HEAD")?.as_deref() != Some(head)
        || !team
            .git(&["rev-list", "--merges", "--max-count=1", oid(head)?])?
            .is_empty()
    {
        return Err(invalid(
            "Use the full linear checkout at the private branch head.",
        ));
    }
    let tree = team.entries(Some(head))?;
    if tree.is_empty() {
        return Err(invalid("Commit a valid seed before bootstrap."));
    }
    team.valid_tree(&tree)
}
