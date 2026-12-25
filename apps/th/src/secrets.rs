//! Team-only Secrets. Reads are entirely local. Only an authenticated
//! refresh or acknowledged online write can replace an encrypted revision.
mod cache;
mod keyring;
mod wire;

use crate::{Error, Result, Workspace, identity};
use cache::Slot;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use zeroize::Zeroizing;

const BASE: &str = "refs/team/base";

pub struct Table {
    pub entries: th_secrets::Entries,
    pub revision: String,
    pub team: String,
    pub binding: String,
    pub checked_at: String,
}

fn invalid() -> Error {
    Error::new(
        3,
        "SECRETS_INVALID",
        "Cannot verify a complete team snapshot. Check the connection and run th sync.",
    )
}
fn denied() -> Error {
    Error::new(
        3,
        "SECRETS_ACCESS_DENIED",
        "Only a team Owner or Editor can read, change or run with Secrets.",
    )
}
fn sign_in() -> Error {
    Error::new(
        3,
        "LOGIN_REQUIRED",
        "Sign in again with th login to restore verified team access.",
    )
}
fn direct() -> Result<()> {
    if std::env::var_os("TH_RUN_ID").is_some() {
        return Err(Error::new(
            3,
            "SECRETS_SCHEDULE_REQUIRED",
            "Review the outer schedule with --with-secrets and use its environment directly.",
        ));
    }
    Ok(())
}

pub fn load(w: &Workspace) -> Result<Table> {
    direct()?;
    let team = w.team()?;
    let slot = Slot::for_team(&team.record)?;
    slot.load(&slot.read()?)
}

pub fn list(w: &Workspace) -> Result<Value> {
    direct()?;
    let team = w.team()?;
    let slot = Slot::for_team(&team.record)?;
    let cache = slot.read()?;
    let mut data = json!({"team":team.record["alias"],"role":cache.role,"checked_at":cache.checked_at,"revision":cache.revision});
    if cache.status == "viewer" {
        // A role check can succeed before the first team commit is adopted.
        // An absent base is distinct from a verified commit declaring no names.
        let names = match declarations(w, None) {
            Ok(names) => Some(names),
            Err(e) if missing_base(w, &e) => None,
            Err(e) => return Err(e),
        };
        let known = names.as_ref() == Some(&cache.declarations) && !cache.revision.is_empty();
        data["declarations"] = json!(names.unwrap_or_default());
        data["missing"] = if known {
            json!(cache.missing)
        } else {
            Value::Null
        };
        data["status"] = json!(if known { "verified" } else { "unknown" });
    } else {
        let table = slot.load(&cache)?;
        data["names"] = json!(table.entries.keys().collect::<Vec<_>>());
    }
    Ok(data)
}

// Probe only on failure. Git reports a missing ref with exit 2 and a
// lookup error with exit 1. Preserve the original failure unless proven absent.
fn missing_base(w: &Workspace, error: &Error) -> bool {
    error.code == "GIT_FAILED"
        && error.data["exit"] == 128
        && matches!(crate::git(&w.root, &["show-ref", "--exists", BASE]),
            Err(e) if e.code == "GIT_FAILED" && e.data["exit"] == 2)
}

// Only declarations from the last adopted team commit are eligible. A
// modified working tree must not turn the Viewer report into a name probe.
fn declarations(w: &Workspace, skill: Option<&str>) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Declaration {
        required: Vec<String>,
    }
    let bad = || {
        Error::input(
            "SECRETS_DECLARATION_INVALID",
            "Check required names in the team's approved Skill secrets.yaml files.",
        )
    };
    // Resolve exactly this ref. A similarly named local branch is not an adoption.
    let base = crate::git(&w.root, &["show-ref", "--verify", "--hash", BASE])?;
    let tree = crate::git(
        &w.root,
        &[
            "--no-replace-objects",
            "ls-tree",
            "-rz",
            &format!("{}^{{commit}}", base.trim_end()),
            "--",
            ".agents/skills",
        ],
    )?;
    let mut result = BTreeSet::new();
    for record in tree.split_terminator('\0') {
        let (meta, path) = record.split_once('\t').ok_or_else(bad)?;
        if path.split('/').count() != 4
            || !path.ends_with("/secrets.yaml")
            || skill.is_some_and(|name| path.split('/').nth(2) != Some(name))
        {
            continue;
        }
        let oid = meta.strip_prefix("100644 blob ").ok_or_else(bad)?;
        let yaml = crate::git(&w.root, &["--no-replace-objects", "cat-file", "blob", oid])?;
        if yaml.len() > 65536 {
            return Err(bad());
        }
        let declared: Declaration = serde_yaml_ng::from_str(&yaml).map_err(|_| bad())?;
        for name in declared.required {
            if !th_secrets::valid_name(&name) {
                return Err(bad());
            }
            result.insert(name);
            if result.len() > th_secrets::MAX_ENTRIES {
                return Err(bad());
            }
        }
    }
    Ok(result.into_iter().collect())
}

// Status is metadata only. It neither requests access nor unlocks a key.
pub fn status(w: &Workspace) -> Option<Value> {
    let c = w.team().ok()?;
    let cache = Slot::for_team(&c.record).ok()?.read().ok()?;
    let status = if cache.status == "ready" {
        "cached"
    } else {
        &cache.status
    };
    Some(
        json!({"team":c.record["alias"],"status":status,"role":cache.role,"revision":cache.revision,"checked_at":cache.checked_at,"freshness":"unknown"}),
    )
}

// Git can confirm a revoked session or membership after the download, even
// in the best-effort final head check. Recheck metadata without unlocking.
pub fn after_sync(c: &Value, report: Value) -> Value {
    if !matches!(report["status"].as_str(), Some("ready" | "viewer")) {
        return report;
    }
    let cache = match Slot::for_team(c).and_then(|slot| slot.read()) {
        Ok(cache) => cache,
        Err(e) => return refresh_error(&e.code),
    };
    match cache.status.as_str() {
        "denied" => refresh_error("SECRETS_ACCESS_DENIED"),
        "signed_out" | "suspended" => refresh_error("LOGIN_REQUIRED"),
        _ if report["status"] == cache.status && report["revision"] == cache.revision => report,
        _ => refresh_error("SECRETS_CHANGED"),
    }
}

pub fn requirements(w: &Workspace, skill: &str) -> Value {
    let Ok(names) = declarations(w, Some(skill)) else {
        return json!({"status":"invalid","required":[],"missing":null});
    };
    let mut data = json!({"status":"unavailable","required":names,"missing":null});
    if let Ok(report) = list(w) {
        data["role"] = report["role"].clone();
        let known = report["names"].as_array();
        let absent = report["missing"].as_array();
        if known.is_none() && absent.is_none() {
            data["status"] = json!("unknown");
        } else {
            let missing = names
                .iter()
                .filter(|name| {
                    let has = |s: &Value| s == name.as_str();
                    known.is_some_and(|all| !all.iter().any(has))
                        || absent.is_some_and(|all| all.iter().any(has))
                })
                .collect::<Vec<_>>();
            data["missing"] = json!(missing);
            data["status"] = json!("verified");
        }
    }
    data
}

pub fn disable(c: &Value, status: &str) -> Result<()> {
    Slot::for_team(c)?.disable(status)
}

pub fn refresh<'a>(c: &Value, login: bool, session: impl FnOnce() -> Result<&'a str>) -> Value {
    let run = || -> Result<Value> {
        let slot = Slot::for_team(c)?;
        let baseline = slot.baseline(login)?;
        let delivery = wire::request(c, session()?, None)?;
        if delivery.role == "viewer" {
            // Verified role loss already invalidated the old grant. Conditionally
            // attach the report only to the resulting viewer state.
            let observed = slot.baseline(false)?;
            if slot.read()?.status != "viewer" {
                return Err(denied());
            }
            slot.install(observed.as_deref(), &delivery)
        } else {
            slot.install(baseline.as_deref(), &delivery)
        }
    };
    run().unwrap_or_else(|e| refresh_error(&e.code))
}

fn refresh_error(code: &str) -> Value {
    let status = match code {
        "SECRETS_ACCESS_DENIED" | "ACCESS_DENIED" => "denied",
        "LOGIN_REQUIRED" => "signed_out",
        _ => "unavailable",
    };
    json!({"status":status,"code":code})
}

pub fn change(w: &Workspace, revision: &str, name: &str, value: Option<&str>) -> Result<Value> {
    direct()?;
    let team = w.team()?;
    let c = &team.record;
    let slot = Slot::for_team(c)?;
    let baseline = slot.baseline(false)?;
    let current = slot.read()?;
    if current.status != "ready" {
        return Err(denied());
    }
    if current.revision != revision {
        return Err(Error::new(
            4,
            "SECRETS_CONFLICT",
            "The local revision changed. Review it before retrying.",
        ));
    }
    // Only the next revision can acknowledge an edit based on this one.
    // The service keeps only the latest receipt. An ID can recur later.
    let successor = revision
        .parse::<u64>()
        .ok()
        .and_then(|base| base.checked_add(1))
        .ok_or_else(invalid)?
        .to_string();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let action = if value.is_some() { "set" } else { "delete" };
    let edit = wire::Edit {
        operation_id: &id,
        expected_revision: revision,
        action,
        name,
        value,
        declarations: declarations(w, None)?,
    };
    let token = Zeroizing::new(identity::session(c)?.0);
    let result = wire::request(c, &token, Some(&edit));
    let matches = |reply: &wire::Delivery| {
        reply.last_request_id.as_deref() == Some(&id)
            && reply.revision == successor
            && matches!(reply.role.as_str(), "owner" | "editor")
    };
    let reply =
        match result {
            Ok(d) if matches(&d) => d,
            Err(e) if matches!(e.exit, 2..=4) && e.code != "SECRETS_INVALID" => return Err(e),
            _ => {
                // The server may have committed before losing the response. Never
                // replay a mutation on a transport error.
                let observed = wire::request(c, &token, None);
                match observed {
                    Ok(d) if matches(&d) => d,
                    _ => return Err(Error::new(
                        5,
                        "SECRETS_WRITE_UNKNOWN",
                        "Cannot confirm this write. Sync and inspect the table before retrying.",
                    )
                    .data(json!({"operation_id":id}))),
                }
            }
        };
    let installed = slot.install(baseline.as_deref(), &reply);
    Ok(
        json!({"team":c["alias"],"name":name,"action":action,"revision":reply.revision,"local_updated":installed.is_ok()}),
    )
}

pub fn rotation(c: &Value, data: &mut Value) {
    data["rotation_recommended"] = json!(true);
    if let Ok(slot) = Slot::for_team(c)
        && let Ok(table) = slot.read().and_then(|cache| slot.load(&cache))
    {
        data["potentially_exposed"] = json!(table.entries.keys().collect::<Vec<_>>());
    }
}
