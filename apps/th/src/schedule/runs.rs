//! Persist the claim before starting the process. A crash never authorizes replay.
use super::{
    Store, Task, Workspace, changed, check_inputs, defined, effective, engine, fingerprint, native,
    stamp, validate_name,
};
use crate::{Error, Result, workspace};
use serde_json::{Value, json};
use std::fs::File;

fn result(record: Value) -> Result<Value> {
    let (exit, code) = match record["outcome"].as_str() {
        Some("success" | "findings") => return Ok(record),
        Some("running" | "unknown") => (5, "SCHEDULE_OUTCOME_UNKNOWN"),
        Some("timeout") => (1, "SCHEDULE_TIMEOUT"),
        Some("blocked") => (4, "SCHEDULE_REVIEW_REQUIRED"),
        _ => (1, "SCHEDULE_RUN_FAILED"),
    };
    Err(Error::new(
        exit,
        code,
        "Check schedule status and logs before another attempt",
    )
    .data(record))
}

fn pending(run: Value) -> Error {
    Error::new(
        5,
        "SCHEDULE_OUTCOME_UNKNOWN",
        "An earlier run has no final result. Check its effects before retiring this task.",
    )
    .data(run)
}

pub(super) fn start(
    w: &Workspace,
    store: &Store,
    task: &Task,
    inputs: &Value,
    guard: File,
    occurrence: Option<&str>,
    token: Option<&str>,
) -> Result<Value> {
    let mut claims = store.runs()?;
    if let Some(active) = claims.active {
        return Err(pending(active));
    }
    if let Some(due) = occurrence {
        if let Some(last) = &claims.occurrence
            && parse(last)? >= parse(due)?
        {
            return Ok(json!({"outcome":"skipped","reason":"already_claimed"}));
        }
        claims.occurrence = Some(due.into());
    }
    let run_id = uuid::Uuid::new_v4().to_string();
    let mut record = json!({"local_id":store.id,"task":task.name,"run_id":run_id,
        "started_at":stamp(),"scheduled_at":occurrence,"trigger":if occurrence.is_some(){"timer"}else{"manual"},
        "outcome":"running","revision":store.settings()?.revision,"digest":inputs["digest"],"confirmation":token});
    claims.active = Some(record.clone());
    store.save_runs(&claims)?;
    let launched = engine::execute(&w.root, task, inputs, &run_id, Some((guard, store)));
    if let Some(active) = store.runs()?.active {
        record["process_group"] = active["process_group"].clone();
    }
    match &launched {
        Ok(data) => record
            .as_object_mut()
            .unwrap()
            .extend(data.as_object().unwrap().clone()),
        Err(e) => {
            record["outcome"] = json!(if e.exit == 1 { "failed" } else { "blocked" });
            record["code"] = json!(e.code);
        }
    }
    record["finished_at"] = json!(stamp());
    if record["cleanup_incomplete"] == true {
        record["outcome"] = json!("unknown");
        claims.active = Some(record.clone());
        store.save_runs(&claims)?;
        let _ = store.log(&record);
        return Err(pending(record));
    }
    claims.active = None;
    if occurrence.is_none() {
        claims.manual = Some(record.clone());
    }
    claims.last = Some(record.clone());
    store
        .save_runs(&claims)
        .map_err(|_| pending(record.clone()))?;
    if store.log(&record).is_err() {
        record["log_warning"] = json!("LOG_WRITE_FAILED");
    }
    if let Err(e) = launched {
        return Err(e.data(record));
    }
    result(record)
}

fn parse(value: &str) -> Result<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(value).map_err(|_| changed())
}

fn trigger(store: &Store, revision: &str) -> Result<Value> {
    let w = workspace::by_id(store.id)?;
    // User timers can wake unrelated tasks at the same minute. Give another
    // task time to verify and spawn, never wait on its execution lease.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let guard = loop {
        match w.read_locked() {
            Err(e) if e.code == "BUSY" && std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            result => break result?,
        }
    };
    let settings = store.settings()?;
    let grant = settings.grant.as_ref().ok_or_else(changed)?;
    if settings.revision != revision || settings.timer_pending {
        return Err(changed());
    }
    let task = effective(
        defined(&w, store.name, &settings)?.ok_or_else(changed)?,
        &settings,
    );
    let input = check_inputs(&w, &task)?;
    if fingerprint(&w, &task, &input)? != grant.fingerprint {
        return Err(changed());
    }
    let due = native::occurrence(&grant.cron)?;
    if native::inspect(store.id, store.name, revision, &grant.cron)? != "installed" {
        return Err(changed());
    }
    if parse(&due)? < parse(&grant.activated)? {
        return Ok(json!({"outcome":"skipped","reason":"before_enablement"}));
    }
    let _lease = store.claim()?;
    start(&w, store, &task, &input, guard, Some(&due), None)
}

pub fn worker(id: &str, name: &str, revision: &str) -> Result<()> {
    validate_name(name)?;
    let store = Store { id, name };
    let s = store.settings()?;
    let grant = s.grant.as_ref().ok_or_else(changed)?;
    if s.revision != revision || s.timer_pending {
        return Err(changed());
    }
    // Activation can exec this worker. Do it before taking any locks or claiming the occurrence.
    let check = crate::update::scheduled(|| {
        native::legacy_pin(id, name, revision, &grant.cron).unwrap_or(false)
    });
    let result = trigger(&store, revision);
    // A oneshot service may lose its remaining processes as soon as the worker exits.
    if let Some(check) = check {
        let _ = check.join();
    }
    match result {
        Ok(v) if v["outcome"] == "skipped" => {
            note(&store, "skipped", &v["reason"]);
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) => {
            if e.data.get("run_id").is_none() {
                note(
                    &store,
                    if matches!(
                        e.code.as_str(),
                        "BUSY" | "SCHEDULE_BUSY" | "WORKSPACE_UNAVAILABLE"
                    ) {
                        "skipped"
                    } else {
                        "blocked"
                    },
                    &json!(e.code),
                );
            }
            Err(e)
        }
    }
}
fn note(store: &Store, outcome: &str, reason: &Value) {
    let _ = store.log(
        &json!({"local_id":store.id,"task":store.name,"run_id":uuid::Uuid::new_v4().to_string(),
        "trigger":"timer","outcome":outcome,"reason":reason,"finished_at":stamp()}),
    );
}
