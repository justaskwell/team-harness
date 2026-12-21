//! Offer one local decision after adoption. A completed sync stays successful
//! even when a timer cannot be renewed.
use super::{
    Plan, Request, Settings, Task, changed, check_inputs, defined, effective, enable, fingerprint,
    plan, store, unknown, validate_name,
};
use crate::{Result, Workspace};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::File;

fn snapshot(w: &Workspace, s: &Settings) -> Result<(Task, String)> {
    validate_name(&s.name)?;
    let t = effective(defined(w, &s.name, s)?.ok_or_else(unknown)?, s);
    let fp = fingerprint(w, &t, &check_inputs(w, &t)?)?;
    Ok((t, fp))
}

// Only include approvals that were current before this sync. A previous
// refusal or an unrelated local edit must not become a batch approval.
pub(crate) fn current(w: &Workspace) -> BTreeMap<String, Task> {
    store::all(&w.binding.local_id)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            let grant = s.grant.as_ref()?;
            if !s.name.contains('/') || s.timer_pending {
                return None;
            }
            let (task, fp) = snapshot(w, &s).ok()?;
            (grant.fingerprint == fp).then_some((s.name, task))
        })
        .collect()
}

pub(crate) fn after_sync(
    w: &Workspace,
    guard: File,
    prior: Option<&BTreeMap<String, Task>>,
    data: &mut Value,
) {
    let mut rows = Vec::new();
    let mut offers = Vec::new();
    let paths = data["updated_paths"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !paths
        .iter()
        .any(|p| p.as_str().is_some_and(|s| s.starts_with(".agents/skills/")))
    {
        return;
    }
    let Ok(mut settings) = store::all(&w.binding.local_id) else {
        data["schedules"] = json!([{"status":"unavailable","next_command":["th","--workspace",w.root,"schedule","status"]}]);
        return;
    };
    settings.sort_by(|a, b| a.name.cmp(&b.name));
    for s in settings {
        let (Some(grant), Some((skill, _))) = (&s.grant, s.name.split_once('/')) else {
            continue;
        };
        let prefix = format!(".agents/skills/{skill}/");
        let files: Vec<_> = paths
            .iter()
            .filter(|p| p.as_str().is_some_and(|v| v.starts_with(&prefix)))
            .collect();
        if files.is_empty() {
            continue;
        }
        let mut row = json!({"task":s.name, "changed_files":files, "status":"paused",
            "next_command":["th","--workspace",w.root,"schedule","enable",s.name]});
        match snapshot(w, &s) {
            Ok((_, fp)) if fp == grant.fingerprint => continue,
            Err(e) => {
                row["status"] = json!("blocked");
                row["code"] = json!(e.code);
                row["next_command"][4] = json!("show");
            }
            Ok((task, fp)) => {
                if let Some(old) = prior.and_then(|p| p.get(&s.name)) {
                    row["previous_timeout"] = json!(old.timeout);
                    row["previous_cron"] = json!(old.cron);
                    offers.push((rows.len(), s.name, s.revision, fp));
                }
                row["cron"] = json!(task.cron);
                row["timeout"] = json!(task.timeout);
                row["run"] = json!(task.run);
            }
        }
        rows.push(row);
    }
    drop(guard);
    if rows.is_empty() {
        return;
    }
    if !offers.is_empty() {
        let prompt = crate::output::renew_prompt(&rows);
        if matches!(
            crate::runtime::prompt(&prompt).as_deref(),
            Ok("y" | "Y" | "yes")
        ) {
            for (index, name, revision, fp) in offers {
                let row = &mut rows[index];
                match renew(w, name, &revision, &fp) {
                    Ok(next) => {
                        row["status"] = json!("renewed");
                        row["next_run_at"] = next;
                        row.as_object_mut().unwrap().remove("next_command");
                    }
                    Err(e) => {
                        row["status"] = json!("failed");
                        row["code"] = json!(e.code);
                    }
                }
            }
        }
    }
    data["schedules"] = Value::Array(rows);
}

fn renew(w: &Workspace, name: String, revision: &str, fp: &str) -> Result<Value> {
    let _guard = w.locked()?;
    let request = Request {
        name,
        cron: None,
        timeout: None,
    };
    let Plan {
        mut state,
        task,
        body,
        ..
    } = plan("schedule.enable", &request, w, vec![])?;
    if state.revision != revision
        || state.grant.is_none()
        || state.timer_pending
        || body["plan"]["fingerprint"] != fp
    {
        return Err(changed());
    }
    enable(
        &request.store(&w.binding.local_id),
        &mut state,
        &task.ok_or_else(unknown)?,
        fp,
    )?;
    Ok(body["next_run_at"].clone())
}
