//! Persist the claim before starting the process. A crash never authorizes replay.
use super::{
    Scope, Store, Task, Workspace, calendar::Calendar, changed, check_inputs, defined, effective,
    engine, fingerprint, stamp, store::Runs, validate_name,
};
use crate::{Error, Result, secrets, workspace};
use serde_json::{Value, json};
use std::fs::File;

fn result(record: Value) -> Result<Value> {
    let (exit, code) = match record["outcome"].as_str() {
        Some("success" | "findings" | "skipped") => return Ok(record),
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

pub(super) fn pending(run: Value) -> Error {
    Error::new(
        5,
        "SCHEDULE_OUTCOME_UNKNOWN",
        "An earlier run has no final result. Check its effects before retiring this task.",
    )
    .data(run)
}

#[derive(Clone, Copy)]
pub(super) enum Trigger<'a> {
    Manual(Option<&'a str>),
    Scheduled { due: &'a str, revision: &'a str },
}

impl Trigger<'_> {
    fn claim(self, claims: &mut Runs) -> Result<bool> {
        if let Self::Scheduled { due, .. } = self {
            if let Some(last) = &claims.occurrence
                && parse(last)? >= parse(due)?
            {
                return Ok(false);
            }
            claims.occurrence = Some(due.into());
        }
        Ok(true)
    }

    fn failure(self, e: &Error) -> &'static str {
        if matches!(self, Self::Scheduled { .. }) && e.code == "SECRETS_KEYSTORE_LOCKED" {
            "skipped"
        } else if e.exit == 1 {
            "failed"
        } else {
            "blocked"
        }
    }
}

fn prepare(w: &Workspace, scope: &Scope, record: &mut Value) -> Result<secrets::Table> {
    record["secrets"] = json!({"delivery":"not_delivered"});
    let table = secrets::load(w)?;
    if !scope.covers(&Scope::capture(&table)) {
        return Err(changed());
    }
    record["secrets"] = json!({
        "team":table.team,"revision":table.revision,"checked_at":table.checked_at,
        "source":"local_snapshot","freshness":"unknown","delivery":"planned"
    });
    Ok(table)
}

fn delivery(launched: &Result<Value>, record: &Value) -> &'static str {
    match launched {
        Err(_) if record["process_group"].is_null() => "not_delivered",
        // The gate helper uses 125/126 if it cannot hand off. An executable
        // can return those same codes, so avoid claiming successful delivery.
        Ok(data)
            if data["cleanup_incomplete"] == false
                && data["outcome"] != "timeout"
                && data["exit_code"]
                    .as_i64()
                    .is_some_and(|n| !matches!(n, 125 | 126)) =>
        {
            "delivered"
        }
        _ => "uncertain",
    }
}

pub(super) fn start(
    w: &Workspace,
    store: &Store,
    task: &Task,
    inputs: &Value,
    guard: File,
    trigger: Trigger<'_>,
    scope: Option<&Scope>,
) -> Result<Value> {
    let (occurrence, token, revision) = match trigger {
        Trigger::Manual(token) => (None, token, store.settings()?.revision),
        Trigger::Scheduled { due, revision } => (Some(due), None, revision.into()),
    };
    // Manual callers hold the lease while validating the confirmation.
    // Keep a scheduled lease ourselves until the final record is durable.
    let worker_lease = occurrence.map(|_| store.claim()).transpose()?;
    let mut claims = store.runs()?;
    if let Some(active) = claims.active {
        return Err(pending(active));
    }
    if !trigger.claim(&mut claims)? {
        return Ok(json!({"outcome":"skipped","reason":"already_claimed"}));
    }
    let run_id = uuid::Uuid::new_v4().to_string();
    let mut record = json!({"local_id":store.id,"task":task.name,"run_id":run_id,
        "started_at":stamp(),"scheduled_at":occurrence,"trigger":if occurrence.is_some(){"scheduled"}else{"manual"},
        "outcome":"running","revision":revision,"digest":inputs["digest"],"confirmation":token});
    // Claim even an occurrence whose key store is locked. A repeated wake
    // for this same minute must not cause a late delivery after unlock.
    // Finish the potentially slow package copy before loading any plaintext.
    let prepared = engine::stage(&w.root, task, inputs).and_then(|stage| {
        let table = scope.map(|s| prepare(w, s, &mut record)).transpose()?;
        if occurrence.is_some() {
            // Team identity can change independently of the checkout lock.
            // Recheck it and the saved grant after staging and key access.
            let current = store.settings()?;
            let grant = current.grant.as_ref().ok_or_else(changed)?;
            let bound = workspace::scheduled_by_id(store.id)?;
            if current.revision != revision
                || bound.root != w.root
                || bound.binding != w.binding
                || grant.fingerprint != fingerprint(&bound, task, inputs, scope)?
            {
                return Err(changed());
            }
        }
        Ok((stage, table))
    });
    claims.active = Some(record.clone());
    store.save_runs(&claims)?;
    let launched = prepared.and_then(|(stage, table)| {
        engine::run(
            &w.root,
            task,
            inputs,
            stage.path(),
            &run_id,
            Some(engine::Launch {
                lock: guard,
                store,
                worker_lease: worker_lease.as_ref(),
            }),
            table,
        )
    });
    if let Some(active) = store.runs()?.active {
        record["process_group"] = active["process_group"].clone();
    }
    if scope.is_some() {
        record["secrets"]["delivery"] = json!(delivery(&launched, &record));
    }
    match &launched {
        Ok(data) => record
            .as_object_mut()
            .unwrap()
            .extend(data.as_object().unwrap().clone()),
        Err(e) => {
            record["outcome"] = json!(trigger.failure(e));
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
    if let Err(e) = launched
        && record["outcome"] != "skipped"
    {
        return Err(e.data(record));
    }
    result(record)
}

fn parse(value: &str) -> Result<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(value).map_err(|_| changed())
}

fn trigger(store: &Store, revision: &str, due: &str) -> Result<Value> {
    let w = workspace::scheduled_by_id(store.id)?;
    // Unrelated tasks can become due at the same minute. Give another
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
    if settings.revision != revision {
        return Err(changed());
    }
    let task = effective(
        defined(&w, store.name, &settings)?.ok_or_else(changed)?,
        &settings,
    );
    let input = check_inputs(&w, &task)?;
    if fingerprint(&w, &task, &input, grant.secrets.as_ref())? != grant.fingerprint {
        return Err(changed());
    }
    let scheduled = parse(due)?;
    let local = scheduled.with_timezone(&chrono::Local);
    if task.cron != grant.cron
        || scheduled > chrono::Utc::now()
        || scheduled <= parse(&grant.activated)?
        || Calendar::parse(&grant.cron)?.closest(&local, false)? != local
    {
        return Err(changed());
    }
    start(
        &w,
        store,
        &task,
        &input,
        guard,
        Trigger::Scheduled { due, revision },
        grant.secrets.as_ref(),
    )
}

pub fn worker(id: &str, name: &str, revision: &str, due: &str) -> Result<()> {
    crate::daemon::worker_parent()?;
    validate_name(name)?;
    let store = Store { id, name };
    parse(due)?;
    let s = store.settings()?;
    if s.revision != revision || s.grant.is_none() {
        note(
            &store,
            revision,
            due,
            "skipped",
            &json!("SCHEDULE_STALE_REVISION"),
        );
        return Err(changed());
    }
    let result = trigger(&store, revision, due);
    match result {
        Ok(v) if v["outcome"] == "skipped" && v.get("run_id").is_none() => {
            note(&store, revision, due, "skipped", &v["reason"]);
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) => {
            if e.data.get("run_id").is_none() {
                note(
                    &store,
                    revision,
                    due,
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
pub(super) fn note(store: &Store, revision: &str, due: &str, outcome: &str, reason: &Value) {
    let _ = store.log(
        &json!({"local_id":store.id,"task":store.name,"run_id":uuid::Uuid::new_v4().to_string(),
        "trigger":"scheduled","scheduled_at":due, "revision":revision, "started_at": null,
        "outcome":outcome,"reason":reason,"finished_at":stamp()}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_scheduled_claim_prevents_replay_after_unlock() {
        let mut claims = Runs::default();
        let wake = Trigger::Scheduled {
            due: "2026-01-01T09:00:00Z",
            revision: "r1",
        };
        assert!(wake.claim(&mut claims).unwrap());
        let error = Error::new(3, "SECRETS_KEYSTORE_LOCKED", "locked");
        assert_eq!(wake.failure(&error), "skipped");
        assert_eq!(Trigger::Manual(None).failure(&error), "blocked");
        assert_eq!(wake.failure(&changed()), "blocked");
        let mut saved: Runs = serde_json::from_value(json!(claims)).unwrap();
        assert!(!wake.claim(&mut saved).unwrap());
        let next = Trigger::Scheduled {
            due: "2026-01-02T09:00:00Z",
            revision: "r1",
        };
        assert!(next.claim(&mut saved).unwrap());
        assert!(!next.claim(&mut saved).unwrap());
    }

    #[test]
    fn uncertain_delivery_is_distinct_from_a_failed_check() {
        assert_eq!(delivery(&Err(changed()), &json!({})), "not_delivered");
        assert_eq!(
            delivery(&Err(changed()), &json!({"process_group":1000})),
            "uncertain"
        );
        for (exit, state) in [
            (0, "delivered"),
            (3, "delivered"),
            (125, "uncertain"),
            (126, "uncertain"),
        ] {
            let result = Ok(json!({"exit_code":exit, "cleanup_incomplete": false}));
            assert_eq!(delivery(&result, &Value::Null), state);
        }
        let timeout = Ok(json!({"outcome":"timeout","exit_code":0,"cleanup_incomplete":false}));
        assert_eq!(delivery(&timeout, &Value::Null), "uncertain");
    }
}
