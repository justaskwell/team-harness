//! A recurring grant approves named entries across value rotations, never a future set of names.
use super::{Settings, Workspace, digest, snapshot, store};
use crate::{Result, secrets::Table, workspace};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{cell::OnceCell, collections::BTreeMap};

// Keep this type separate from Table. It is persisted in the local task settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scope {
    binding: String,
    revision: String,
    entries: BTreeMap<String, String>,
}

impl Scope {
    pub(super) fn capture(table: &Table) -> Self {
        Self {
            binding: table.binding.clone(),
            revision: table.revision.clone(),
            entries: table
                .entries
                .iter()
                .map(|(k, v)| (k.clone(), v.id.clone()))
                .collect(),
        }
    }

    // Even an empty table requires a distinct approval. Binding entry IDs
    // permits value rotation while protecting against deletion and recreation.
    pub(super) fn bind(&self, inputs: &str) -> Result<String> {
        digest(&(inputs, &self.binding, &self.entries))
    }

    pub(super) fn covers(&self, current: &Self) -> bool {
        self.binding == current.binding && self.entries == current.entries
    }

    pub(super) fn report(&self, current: &Snapshot) -> Value {
        let mut report = current.metadata.clone();
        let scope = &current.scope;
        // Don't expose names from a previous account or team after rebinding.
        if self.binding != scope.binding {
            report["binding_changed"] = json!(true);
            return report;
        }
        let mut removed = vec![];
        let mut recreated = vec![];
        for (name, id) in &self.entries {
            match scope.entries.get(name) {
                None => removed.push(name),
                Some(now) if now != id => recreated.push(name),
                Some(_) => {}
            }
        }
        let added: Vec<_> = scope
            .entries
            .keys()
            .filter(|k| !self.entries.contains_key(*k))
            .collect();
        report["approved_revision"] = json!(self.revision);
        report["added"] = json!(added);
        report["removed"] = json!(removed);
        report["recreated"] = json!(recreated);
        report
    }
}

// One inspection uses one consistent revision across tasks and releases all
// decrypted values before scanning packages or consulting the scheduler.
pub(super) type Inspection = OnceCell<Result<Snapshot>>;

pub(super) struct Snapshot {
    pub scope: Scope,
    metadata: Value,
}

impl Snapshot {
    pub fn load(w: &Workspace) -> Result<Self> {
        Ok(Self::new(&crate::secrets::load(w)?))
    }
    fn new(table: &Table) -> Self {
        let scope = Scope::capture(table);
        let metadata = json!({
            "team":table.team,"revision":table.revision,"checked_at":table.checked_at,
            "freshness":"unknown","names":scope.entries.keys().collect::<Vec<_>>()
        });
        Self { scope, metadata }
    }
    pub fn review(mut self) -> (Scope, Value) {
        self.metadata["warning"] = json!(
            "The program and its descendants can read every team entry. Host software, external imports and workspace data can change. In-place rotations keep a recurring approval even if upstream privileges change. Create a new entry for a different purpose."
        );
        (self.scope, self.metadata)
    }
}

pub(super) fn reapprove(w: &Workspace, name: &str, secrets: bool) -> Value {
    let mut args = vec![
        json!("th"),
        json!("--workspace"),
        json!(w.root),
        json!("schedule"),
        json!("enable"),
        json!(name),
    ];
    if secrets {
        args.push(json!("--with-secrets"));
    }
    Value::Array(args)
}

impl Settings {
    pub(super) fn scope(&self) -> Option<&Scope> {
        self.grant.as_ref()?.secrets.as_ref()
    }
}

/// Every job with a grant receives the complete table. Include other checkouts
/// registered against this connection in the deletion preview.
pub fn affected(w: &Workspace, _name: &str) -> Vec<String> {
    let mut checkouts = vec![w.binding.local_id.clone()];
    if let Ok(rows) = workspace::config().and_then(|v| workspace::registrations(&v)) {
        for row in rows {
            if row.connection_id == w.binding.connection_id && row.local_id != w.binding.local_id {
                checkouts.push(row.local_id);
            }
        }
    }
    let mut tasks = Vec::new();
    for id in checkouts {
        for s in store::all(&id).unwrap_or_default() {
            if s.scope().is_some() {
                tasks.push(if id == w.binding.local_id {
                    s.name
                } else {
                    format!("{} ({id})", s.name)
                });
            }
        }
    }
    tasks.sort();
    tasks
}

/// Check all secret-bearing grants even on a sync with no Git changes.
/// This path reports status only. Batch renewal cannot change these grants.
pub fn secrets_status(w: &Workspace) -> Value {
    let mut tasks = match store::all(&w.binding.local_id) {
        Ok(tasks) => tasks,
        Err(e) => {
            return json!([{"status":"blocked","code":e.code,
            "next_command":["th","--workspace",w.root,"schedule","status"]}]);
        }
    };
    tasks.retain(|s| s.scope().is_some());
    if tasks.is_empty() {
        return json!([]);
    }
    tasks.sort_by(|a, b| a.name.cmp(&b.name));
    let table = Snapshot::load(w);
    let mut rows = Vec::new();
    for s in tasks {
        let Some(grant) = &s.grant else { continue };
        let Some(scope) = &grant.secrets else {
            continue;
        };
        let mut row = json!({"task":s.name});
        match (&table, snapshot(w, &s)) {
            (Ok(table), Ok((_, fp))) => {
                row["secrets"] = scope.report(table);
                let code_changed = fp != grant.fingerprint;
                row["code_changed"] = json!(code_changed);
                if code_changed || !scope.covers(&table.scope) {
                    row["status"] = json!("paused");
                    row["code"] = json!("SCHEDULE_REVIEW_REQUIRED");
                    row["next_command"] = reapprove(w, &s.name, true);
                } else {
                    row["status"] = json!("current");
                }
            }
            (Err(e), _) => blocked(&mut row, w, &s.name, &e.code),
            (_, Err(e)) => blocked(&mut row, w, &s.name, &e.code),
        }
        rows.push(row);
    }
    Value::Array(rows)
}

fn blocked(row: &mut Value, w: &Workspace, name: &str, code: &str) {
    row["status"] = json!("blocked");
    row["code"] = json!(code);
    row["next_command"] = json!(["th", "--workspace", w.root, "schedule", "show", name]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use th_secrets::Entry;

    const SAMPLE: &str = "salted caramel";

    fn entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            value: SAMPLE.into(),
        }
    }

    #[test]
    fn recurring_scope_uses_identity_across_rotations_and_missed_revisions() {
        let mut table = Table {
            team: "team".into(),
            checked_at: "now".into(),
            binding: "account-v1".into(),
            revision: "v1".into(),
            entries: BTreeMap::from([("SERVICE".into(), entry("original"))]),
        };
        let saved = json!(Scope::capture(&table));
        assert!(!saved.to_string().contains(SAMPLE));
        assert!(
            !Snapshot::new(&table)
                .review()
                .1
                .to_string()
                .contains(SAMPLE)
        );
        let grant: Scope = serde_json::from_value(saved).unwrap();
        let fp = grant.bind("code").unwrap();
        assert_ne!(fp, "code");
        assert_ne!(fp, grant.bind("other-code").unwrap());
        assert!(grant.covers(&Scope::capture(&table)));
        table.revision = "v2".into();
        table.entries.get_mut("SERVICE").unwrap().value.clear();
        assert!(grant.covers(&Scope::capture(&table)));
        assert_eq!(fp, Scope::capture(&table).bind("code").unwrap());
        table.revision = "v5".into();
        table.entries.insert("OTHER".into(), entry("new"));
        assert!(!grant.covers(&Scope::capture(&table)));
        assert_eq!(
            grant.report(&Snapshot::new(&table))["added"],
            json!(["OTHER"])
        );
        table.entries.clear();
        assert!(!grant.covers(&Scope::capture(&table)));
        assert_eq!(
            grant.report(&Snapshot::new(&table))["removed"],
            json!(["SERVICE"])
        );
        table.entries.insert("SERVICE".into(), entry("replacement"));
        assert!(!grant.covers(&Scope::capture(&table)));
        let report = grant.report(&Snapshot::new(&table));
        assert!(!report.to_string().contains(SAMPLE));
        assert_eq!(report["recreated"], json!(["SERVICE"]));
        assert_eq!(report["removed"], json!([]));
        assert_eq!(report["approved_revision"], "v1");
        assert_eq!(report["revision"], "v5");
    }

    #[test]
    fn another_account_or_new_authorization_needs_fresh_approval() {
        let mut table = Table {
            team: "team".into(),
            checked_at: "now".into(),
            binding: "account-v1".into(),
            revision: "v1".into(),
            entries: BTreeMap::from([("PREVIOUS".into(), entry("original"))]),
        };
        let grant = Scope::capture(&table);
        table.binding = "account-v2".into();
        assert!(!grant.covers(&Scope::capture(&table)));
        assert_ne!(
            grant.bind("code").unwrap(),
            Scope::capture(&table).bind("code").unwrap()
        );
        table.entries.clear();
        let report = grant.report(&Snapshot::new(&table));
        assert_eq!(report["binding_changed"], true);
        assert!(!report.to_string().contains("PREVIOUS"));
        let empty = Scope::capture(&table);
        assert!(empty.covers(&Scope::capture(&table)));
        assert_ne!(empty.bind("code").unwrap(), "code");
        table.entries.insert("NEW".into(), entry("new"));
        assert!(!empty.covers(&Scope::capture(&table)));
    }
}
