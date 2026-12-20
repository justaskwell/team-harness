//! One workspace lock covers local state and Git transactions. Team requests
//! always use the registered connection, never an endpoint from the checkout.
mod adopt;
mod git;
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
    connection: &'a Value,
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

// Reuse the wire and local record readers during migration. Never resume a
// submission, reconcile Git refs or rewrite the user's files here.
pub fn verify_storage(
    w: &crate::workspace::Workspace,
    state: &Path,
    names: &[String],
) -> Result<()> {
    let connection = w.team()?;
    let t = Team {
        root: &w.root,
        state: state.to_owned(),
        connection: &connection,
    };
    let binding = t.binding()?;
    let mut requests = std::collections::HashMap::new();
    for r in t.requests()? {
        oid(&r.base)?;
        oid(&r.tree)?;
        if let Some(commit) = &r.commit {
            oid(commit)?;
        }
        requests.insert(r.preview_id.clone(), r);
    }
    for name in names {
        if name.starts_with("req-") {
            continue; // Parsed together by requests().
        }
        if name.starts_with("p_") {
            let p = t.frozen(name)?;
            if let Some(r) = requests.remove(name)
                && (r.base != p.base || r.tree != p.expected_tree)
            {
                return Err(invalid("Submission does not match its preview"));
            }
            continue;
        }
        if name == "adoption" {
            t.verify_pending_index()?;
            continue;
        }
        let data: Value = record(&state.join(format!("{name}.json")))?;
        if data["binding"] != binding {
            return Err(invalid("Different team or checkout"));
        }
        let field = |key: &str| {
            data[key]
                .as_str()
                .ok_or_else(|| invalid("Missing checkpoint field"))
        };
        match name.as_str() {
            "target" => {
                oid(field("head")?)?;
                oid(field("tree")?)?;
            }
            "history-proof" => {
                oid(field("commit")?)?;
            }
            _ if name.strip_prefix("review-") == Some(oid(field("target")?)?)
                && !field("fingerprint")?.is_empty() => {}
            _ => return Err(invalid("Unknown review record")),
        }
    }
    if requests.values().any(publish::Submission::pending) {
        return Err(invalid("The pending request is missing its preview"));
    }
    Ok(())
}

// Caller holds the checkout lock and separately enforces retention and ownership.
pub fn expired_candidates(w: &crate::Workspace) -> Result<Vec<PathBuf>> {
    let state = crate::workspace::state(&w.root);
    if w.binding["mode"] != "team" || state.join("adoption.json").try_exists()? {
        return Ok(Vec::new());
    }
    let connection = w.team()?;
    let t = Team {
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
    connection: &Value,
    interactive: bool,
) -> Result<Value> {
    let ctx = Team {
        root,
        connection,
        state: crate::workspace::state(root),
    };
    match op {
        "init" | "sync" => ctx.sync(m, op == "init"),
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
    fn workspace(&self) -> Result<&str> {
        self.connection["workspace_id"]
            .as_str()
            .ok_or_else(|| invalid("Missing team ID"))
    }
    fn binding(&self) -> Result<Value> {
        let workspace: Value =
            serde_json::from_slice(&fs::read(self.state.join("workspace.json"))?)?;
        let c = self.connection;
        if c["account_id"].as_str().is_none() || workspace["connection_id"] != c["connection_id"] {
            return Err(invalid("Check workspace identity"));
        }
        Ok(
            json!({"local_id":workspace["local_id"],"connection_id":c["connection_id"],"workspace_id":self.workspace()?,"account_id":c["account_id"],"server":c["server"]}),
        )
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
                let v = self.view()?;
                let t = self.entries(Some(b))?;
                info["local_overlap"] = json!(
                    v.paths()
                        .into_iter()
                        .filter(|p| t.get(*p) != v.team.get(*p))
                        .collect::<Vec<_>>()
                );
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
                self.save(&format!("review-{}.json",remote.head),&json!({"format":1,"target":remote.head,"binding":self.binding()?,"fingerprint":self.fingerprint()?}))?;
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
                        "Confirm the original publication before adopting",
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
            || review["binding"] != self.binding()?
            || !self.ancestor(id, last)?
            || !self.ancestor(
                base.ok_or_else(|| invalid("Workspace is not initialized"))?,
                id,
            )?
            || review["fingerprint"] != self.fingerprint()?
        {
            return Err(conflict(
                "REVIEW_CHANGED",
                "Review the latest differences and local work before adoption.",
            ));
        }
        Ok(())
    }
}
