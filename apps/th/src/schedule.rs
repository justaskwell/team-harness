//! A template is data. A recurring authorization is local to one registration.
mod access;
mod engine;
mod native;
pub(super) mod renew;
mod runs;
pub(crate) mod store;

use crate::{Error, Result, Workspace, page, resources::links::valid_name, review, workspace};
use access::{Inspection, Scope, Snapshot};
pub use access::{affected, secrets_status};
use clap::ArgMatches;
use engine::Task;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use store::{Grant, Settings, Store, digest};

fn validate_name(name: &str) -> Result<()> {
    if name.split('/').count() > 2 || !name.split('/').all(valid_name) {
        return Err(Error::input(
            "INVALID_TASK",
            "Use a personal name or skill/task",
        ));
    }
    Ok(())
}
fn source(name: &str) -> &'static str {
    if name.contains('/') {
        "skill"
    } else {
        "personal"
    }
}
fn stamp() -> String {
    chrono::Utc::now().to_rfc3339()
}
fn changed() -> Error {
    Error::new(
        4,
        "SCHEDULE_REVIEW_REQUIRED",
        "The task, input files, workspace or approved Secrets changed. Save a new review.",
    )
    .data(json!({"requires_user":true,"next_action":"schedule.show"}))
}
fn unknown() -> Error {
    Error::input(
        "UNKNOWN_TASK",
        "Check th schedule list and any recipe errors",
    )
}
fn fingerprint(w: &Workspace, t: &Task, inputs: &Value, scope: Option<&Scope>) -> Result<String> {
    let owner = if w.binding.mode == "team" {
        let c = w.team()?;
        json!([
            c.server,
            c.workspace_id,
            c.account_id,
            c.binding_id,
            c.application_id
        ])
    } else {
        Value::Null
    };
    let code = digest(&(&w.binding, owner, t, inputs))?;
    match scope {
        Some(s) => s.bind(&code),
        None => Ok(code),
    }
}
fn snapshot(w: &Workspace, s: &Settings) -> Result<(Task, String)> {
    validate_name(&s.name)?;
    let t = effective(defined(w, &s.name, s)?.ok_or_else(unknown)?, s);
    let fp = fingerprint(w, &t, &check_inputs(w, &t)?, s.scope())?;
    Ok((t, fp))
}
fn defined(w: &Workspace, name: &str, s: &Settings) -> Result<Option<Task>> {
    if !name.contains('/') {
        return Ok(s.personal.clone());
    }
    let (tasks, warnings) = engine::discover(&w.root)?;
    if let Some(task) = tasks.into_iter().find(|t| t.name == name) {
        return Ok(Some(task));
    }
    let prefix = format!(".agents/skills/{}/", name.split('/').next().unwrap());
    if let Some(problem) = warnings.iter().find(|p| {
        p["path"]
            .as_str()
            .is_some_and(|path| path.starts_with(&prefix))
    }) {
        return Err(Error::input(
            "SCHEDULE_INVALID_RECIPE",
            "Review the package before executing it",
        )
        .data(problem.clone()));
    }
    Ok(None)
}
fn effective(mut task: Task, s: &Settings) -> Task {
    if let Some(cron) = &s.cron {
        task.cron.clone_from(cron);
    }
    if let Some(limit) = s.timeout {
        task.timeout = limit;
    }
    task
}
pub fn retire(id: &str) -> Result<()> {
    let mut failure = None;
    for mut s in store::all(id)? {
        if s.grant.is_none() && !s.timer_pending {
            continue;
        }
        let name = s.name.clone();
        if let Err(e) = (Store { id, name: &name }).disable(&mut s, false) {
            failure = Some(e);
        }
    }
    failure.map_or(Ok(()), Err)
}
pub fn readiness() -> Result<()> {
    native::available()
}
fn check_inputs(w: &Workspace, t: &Task) -> Result<Value> {
    if workspace::state(&w.root)
        .join("adoption.json")
        .try_exists()?
    {
        return Err(Error::new(
            4,
            "ALIGNMENT_REQUIRED",
            "Resume interrupted adoption before running tasks",
        ));
    }
    engine::inspect(&w.root, t)
}

fn details(
    w: &Workspace,
    store: &Store,
    original: Option<Task>,
    s: &Settings,
    verbose: bool,
    inspected: &Inspection,
) -> Result<Value> {
    let mut blockers = Vec::new();
    let mut timer = if s.timer_pending {
        "cleanup_pending"
    } else {
        "inactive"
    }
    .to_string();
    let mut approval = "none";
    let mut can_renew = false;
    let mut next = None;
    if let Some(grant) = &s.grant {
        timer = match native::inspect(store.id, store.name, &s.revision, &grant.cron) {
            Ok(state) => state,
            Err(e) => {
                blockers.push(json!({"code":e.code,"requires_user":false}));
                "unavailable".into()
            }
        };
        if timer != "installed" && timer != "unavailable" {
            blockers.push(json!({"code":"SCHEDULE_TIMER_DRIFT","requires_user":false}));
        }
        approval = "stale";
        next = native::next(&grant.cron).ok();
    }
    if s.timer_pending {
        blockers.push(json!({"code":"SCHEDULE_CLEANUP_INCOMPLETE","requires_user":false}));
    }
    let mut row = json!({"task":store.name,"source":source(store.name),"local_id":store.id,"enabled":s.grant.is_some(),
        "timer_state":timer,"backend":native::backend(),"next_run_at":next,"catch_up":"coalesce_on_wake"});
    if let Some(task) = original {
        if verbose {
            row["overrides"] = json!({"cron":s.cron,"timeout":s.timeout});
            row["recommended_cron"] = json!(task.cron);
            row["recommended_timeout"] = json!(task.timeout);
        }
        let task = effective(task, s);
        row["description"] = json!(task.description);
        row["cron"] = json!(task.cron);
        row["timeout"] = json!(task.timeout);
        match check_inputs(w, &task) {
            Ok(input) => {
                if let Some(g) = &s.grant
                    && g.fingerprint == fingerprint(w, &task, &input, s.scope())?
                {
                    approval = "current";
                } else if s.grant.is_some() {
                    can_renew = true;
                }
                if verbose {
                    row["inputs"] = input;
                }
            }
            Err(e) => blockers.push(json!({"code":e.code,"requires_user":false})),
        }
    } else {
        blockers.push(json!({"code":"TASK_SOURCE_MISSING","requires_user":true}));
    }
    if let Some(scope) = s.scope() {
        match inspected.get_or_init(|| Snapshot::load(w)) {
            Ok(table) => {
                row["secrets"] = scope.report(table);
                if approval == "current" && !scope.covers(&table.scope) {
                    approval = "stale";
                    can_renew = true;
                }
            }
            Err(e) => {
                approval = "blocked";
                row["secrets"] = json!({"code":e.code});
                blockers.push(json!({"code":e.code,"requires_user":true}));
            }
        }
    }
    if approval == "stale" {
        let mut reason = json!({"code":"SCHEDULE_REVIEW_REQUIRED","requires_user":true});
        if can_renew {
            reason["next_command"] = access::reapprove(w, store.name, s.scope().is_some());
        }
        blockers.push(reason);
    }
    let runs = store.runs()?;
    if let Some(active) = &runs.active {
        row["active_run"] = active.clone();
        if !store.running(active)? {
            blockers.push(json!({"code":"SCHEDULE_OUTCOME_UNKNOWN","requires_user":true,"next_action":"schedule.remove"}));
            row["active_run"]["outcome"] = json!("unknown");
        }
    }
    row["last_run"] = json!(runs.last);
    row["active_run_id"] = runs
        .active
        .as_ref()
        .map_or(Value::Null, |a| a["run_id"].clone());
    row["approval"] = json!(approval);
    row["blockers"] = json!(blockers);
    Ok(row)
}

fn inspect(op: &str, m: &ArgMatches, w: &Workspace) -> Result<Value> {
    let id = w.binding.local_id.as_str();
    let name = m
        .try_get_one::<String>("task")
        .ok()
        .flatten()
        .map(String::as_str);
    if let Some(n) = name {
        validate_name(n)?;
    }
    if op == "schedule.logs" {
        let run = m.get_one::<String>("run").map(String::as_str);
        return page(m, store::logs(id, name, run, m.get_flag("failed"))?);
    }
    let filter = m.try_get_one::<String>("source").ok().flatten();
    let (tasks, warnings) = engine::discover(&w.root)?;
    let mut defs: BTreeMap<_, _> = tasks
        .into_iter()
        .map(|t| (t.name.clone(), Some(t)))
        .collect();
    for s in store::all(id)? {
        defs.entry(s.name).or_insert(s.personal);
    }
    let inspected = Inspection::new();
    let mut rows = Vec::new();
    for (key, t) in defs {
        if name.is_some_and(|n| key != n) || filter.is_some_and(|f| f != source(&key)) {
            continue;
        }
        let store = Store { id, name: &key };
        rows.push(details(
            w,
            &store,
            t,
            &store.settings()?,
            op == "schedule.show",
            &inspected,
        )?);
    }
    if name.is_some() {
        return rows
            .pop()
            .ok_or_else(|| unknown().data(json!({"warnings":warnings})));
    }
    let mut data = page(m, rows)?;
    data["warnings"] = json!(warnings);
    data["local_id"] = json!(id);
    Ok(data)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Request {
    name: String,
    cron: Option<String>,
    timeout: Option<u64>,
    #[serde(default)]
    with_secrets: bool,
}

impl Request {
    fn parse(m: &ArgMatches) -> Result<Self> {
        let name = m.get_one::<String>("task").ok_or_else(unknown)?.clone();
        validate_name(&name)?;
        let flag = |key| m.try_get_one::<String>(key).ok().flatten();
        let timeout = flag("timeout")
            .map(|v| {
                v.parse()
                    .map_err(|_| Error::input("INVALID_TIMEOUT", "Use positive whole seconds"))
            })
            .transpose()?;
        Ok(Self {
            name,
            cron: flag("cron").cloned(),
            timeout,
            with_secrets: m.try_get_one::<bool>("with-secrets").ok().flatten() == Some(&true),
        })
    }

    fn store<'a>(&'a self, id: &'a str) -> Store<'a> {
        Store {
            id,
            name: &self.name,
        }
    }
}

struct Plan {
    digest: String,
    body: Value,
    task: Option<Task>,
    state: Settings,
    scope: Option<Scope>,
}
fn plan(op: &str, request: &Request, w: &Workspace, program: Vec<String>) -> Result<Plan> {
    let store = request.store(w.binding.local_id.as_str());
    let name = store.name;
    let mut state = store.settings()?;
    let mut body = json!({"operation":op,"local_id":store.id,"task":name,"source":source(name),
        "backend":native::backend(),"blockers":[],"workspace":w.root});
    let mut task = None;
    let mut scope = None;
    let mut facts = json!({"state":state,"binding":w.binding,"root":w.root,
        "backend":native::backend(),"uid":rustix::process::geteuid().as_raw()});
    body["user_id"] = facts["uid"].clone();
    if matches!(op, "schedule.disable" | "schedule.remove") {
        if state.revision.is_empty()
            && store.runs()?.active.is_none()
            && defined(w, name, &state)?.is_none()
        {
            return Err(unknown());
        }
        body["plan"] = json!({"enabled":false,"remove_settings":op=="schedule.remove","active_run":store.runs()?.active,
            "remove_timer":state.grant.is_some() || state.timer_pending});
    } else {
        let mut chosen = if op == "schedule.add" {
            if !valid_name(name) {
                return Err(Error::input(
                    "INVALID_TASK",
                    "Personal tasks have an unqualified name",
                ));
            }
            if state.personal.is_some() {
                return Err(Error::new(
                    4,
                    "TASK_EXISTS",
                    "Choose a new name or inspect the existing task",
                ));
            }
            Task {
                name: name.into(),
                description: format!("Personal task {name}"),
                cron: String::new(),
                timeout: 300,
                run: program,
            }
        } else {
            effective(defined(w, name, &state)?.ok_or_else(unknown)?, &state)
        };
        if let Some(cron) = &request.cron {
            chosen.cron.clone_from(cron);
        }
        if let Some(timeout) = request.timeout {
            chosen.timeout = timeout;
        }
        let input = check_inputs(w, &chosen)?;
        let preview = if request.with_secrets {
            // Noninteractive key-store preflight. Drop all values before the
            // user prompt, review persistence or timer installation.
            let (grant, summary) = Snapshot::load(w)?.review();
            scope = Some(grant);
            Some(summary)
        } else {
            None
        };
        let approved = fingerprint(w, &chosen, &input, scope.as_ref())?;
        if op == "schedule.enable" {
            native::available()?;
            facts["timer_state"] = json!(if let Some(g) = &state.grant {
                native::inspect(store.id, name, &state.revision, &g.cron)?
            } else {
                "inactive".to_string()
            });
            body["timer_state"] = facts["timer_state"].clone();
            if request.cron.is_some() {
                state.cron = Some(chosen.cron.clone());
            }
            if request.timeout.is_some() {
                state.timeout = Some(chosen.timeout);
            }
        } else if op == "schedule.run" {
            facts["previous_attempt"] = store.runs()?.manual.unwrap_or_default()["run_id"].clone();
        }
        facts["approved"] = json!(approved);
        body["plan"] = json!({"inputs":input,"cron":chosen.cron,"timeout":chosen.timeout,"description":chosen.description,
            "execution":match op{"schedule.run"=>"once","schedule.enable"=>"recurring",_=>"disabled"},
            "previously_approved":state.grant.as_ref().map(|g|&g.fingerprint),"fingerprint":approved});
        if let Some(preview) = preview {
            body["plan"]["secrets"] = preview;
        }
        if op == "schedule.enable" {
            body["plan"]["overrides"] = json!({"cron":state.cron,"timeout":state.timeout});
            body["next_run_at"] = json!(native::next(&chosen.cron)?);
        }
        task = Some(chosen);
    }
    // Bind the facts used for execution, excluding the time-dependent next wake estimate.
    let digest = digest(&(op, name, facts, &body["plan"]))?;
    Ok(Plan {
        digest,
        body,
        task,
        state,
        scope,
    })
}

fn enable(
    store: &Store,
    state: &mut Settings,
    task: &Task,
    fp: &str,
    scope: Option<Scope>,
) -> Result<()> {
    let _lease = store.claim()?;
    if let Some(g) = &state.grant
        && g.fingerprint == fp
        && native::inspect(store.id, store.name, &state.revision, &task.cron)? == "installed"
    {
        // Identical timing may still pin an explicit personal override.
        return store.save(state);
    }
    state.grant = None;
    state.timer_pending = true;
    state.revision = uuid::Uuid::new_v4().to_string();
    store.save(state)?;
    native::install(store.id, store.name, &state.revision, &task.cron).map_err(|e| {
        Error::new(
            6,
            "SCHEDULE_CLEANUP_INCOMPLETE",
            "Task is inactive. Inspect the timer and retry enablement or disable.",
        )
        .data(json!({"reason":e.code,"enabled":false,"next_action":"schedule.status"}))
    })?;
    state.grant = Some(Grant {
        fingerprint: fp.into(),
        activated: stamp(),
        cron: task.cron.clone(),
        secrets: scope,
    });
    state.timer_pending = false;
    store.save(state)
}
pub fn run(op: &str, m: &ArgMatches, w: &Workspace, interactive: bool) -> Result<Value> {
    let id = w.binding.local_id.as_str();
    if matches!(
        op,
        "schedule.list" | "schedule.show" | "schedule.status" | "schedule.logs"
    ) {
        return inspect(op, m, w);
    }
    if matches!(op, "schedule.run" | "schedule.enable") {
        if m.get_flag("apply") {
            let request = Request::parse(m)?;
            return execute(w, op, &request, w.locked()?, None);
        }
        let token = if let Some(token) = m.get_one::<String>("confirm") {
            token.clone()
        } else {
            if !interactive && !m.get_flag("review") {
                return Err(Error::input(
                    "SCHEDULE_CONFIRMATION_REQUIRED",
                    "Use --apply to proceed now or --review to decide later.",
                )
                .data(json!({"requires_user":true,"next_action":op})));
            }
            let request = Request::parse(m)?;
            let guard = w.locked()?;
            let Plan {
                mut body, digest, ..
            } = plan(op, &request, w, vec![])?;
            let token = review::save(w, op, &json!({"request":request,"digest":digest}))?;
            body["mode"] = json!("review");
            body["review_id"] = json!(token);
            body["confirm_command"] = json!([
                "th",
                "--workspace",
                w.root,
                "schedule",
                op.trim_start_matches("schedule."),
                "--confirm",
                token,
                "--json"
            ]);
            if m.get_flag("review") {
                return Ok(body);
            }
            drop(guard);
            let question = if op == "schedule.run" {
                "Run now?"
            } else {
                "Enable this schedule?"
            };
            let answer = crate::runtime::prompt(&format!(
                "{}{question} [y/N]",
                crate::output::task_prompt(&body)
            ));
            if !matches!(answer.as_deref().map(str::trim), Ok("y" | "Y" | "yes")) {
                let _guard = w.locked()?;
                review::consume(w, op, &token)?;
                answer?;
                return Err(Error::input("CANCELLED", "No schedule changes applied"));
            }
            token
        };
        return confirm(w, op, &token);
    }

    let request = Request::parse(m)?;
    let store = request.store(id);
    let dry = m.get_flag("dry-run");
    let _guard = if dry { w.read_locked()? } else { w.locked()? };
    let program = m
        .try_get_many::<String>("program")
        .ok()
        .flatten()
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let Plan {
        mut body,
        mut state,
        task,
        ..
    } = plan(op, &request, w, program)?;
    if dry {
        body["mode"] = json!("dry_run");
        return Ok(body);
    }
    if op == "schedule.add" {
        state.personal = task;
        state.revision = uuid::Uuid::new_v4().to_string();
        store.save(&state)?;
    } else {
        store.disable(&mut state, op == "schedule.remove")?;
    }
    outcome(&store, &state, op)
}

fn confirm(w: &Workspace, op: &str, token: &str) -> Result<Value> {
    let guard = w.locked()?;
    let mut saved = review::load(w, op, token)?;
    let request: Request = serde_json::from_value(saved["request"].take())?;
    validate_name(&request.name)?;
    execute(w, op, &request, guard, Some((token, &saved["digest"])))
}

fn execute(
    w: &Workspace,
    op: &str,
    request: &Request,
    guard: std::fs::File,
    review: Option<(&str, &Value)>,
) -> Result<Value> {
    let store = request.store(w.binding.local_id.as_str());
    let _manual = (op == "schedule.run").then(|| store.claim()).transpose()?;
    let Plan {
        body,
        task,
        mut state,
        digest,
        scope,
    } = plan(op, request, w, vec![])?;
    let task = task.ok_or_else(unknown)?;
    if let Some((token, expected)) = review {
        if expected != &digest {
            return Err(changed());
        }
        // Consume before any effect. Both paths persist the run claim or
        // pending timer state before launch or installation.
        review::consume(w, op, token)?;
    }
    if op == "schedule.run" {
        return runs::start(
            w,
            &store,
            &task,
            &body["plan"]["inputs"],
            guard,
            runs::Trigger::Manual(review.map(|(token, _)| token)),
            scope.as_ref(),
        );
    }
    enable(
        &store,
        &mut state,
        &task,
        body["plan"]["fingerprint"].as_str().ok_or_else(changed)?,
        scope,
    )?;
    let mut result = outcome(&store, &state, op)?;
    result["next_run_at"] = body["next_run_at"].clone();
    if let Some(metadata) = body["plan"].get("secrets") {
        result["secrets"] = metadata.clone();
    }
    Ok(result)
}

fn outcome(store: &Store, state: &Settings, op: &str) -> Result<Value> {
    Ok(
        json!({"local_id":store.id,"task":store.name,"enabled":state.grant.is_some(),"removed":op=="schedule.remove",
        "active_run":store.runs()?.active,"revision":state.revision,"operation":op}),
    )
}
pub use engine::launch;
pub use native::timing;
pub use runs::worker;

/// Only a package in the selected checkout can provide scheduled tasks.
pub fn skill_diagnostics(w: Option<&Workspace>, name: &str) -> Value {
    let mut report = json!({"backend":native::backend(),"tasks":[],"declaration":"no_workspace"});
    let Some(w) = w else { return report };
    report["recipe"] = json!(
        w.root
            .join(".agents/skills")
            .join(name)
            .join("schedules.yaml")
    );
    let tasks = match engine::package(&w.root, name) {
        Ok(tasks) => tasks,
        Err(e) => {
            report["declaration"] = json!("invalid");
            report["error"] = json!({"code":e.code,"data":e.data});
            return report;
        }
    };
    if tasks.is_empty() {
        report["declaration"] = json!("none");
        return report;
    }
    report["declaration"] = json!("valid");
    let available = native::available();
    report["available"] = json!(available.is_ok());
    if let Err(e) = available {
        report["error"] = json!({"code":e.code,"message":e.message});
    }
    let inspected = Inspection::new();
    let mut rows = Vec::new();
    for task in tasks {
        let key = task.name.clone();
        let store = Store {
            id: &w.binding.local_id,
            name: &key,
        };
        let row = store
            .settings()
            .and_then(|s| details(w, &store, Some(task), &s, false, &inspected));
        match row {
            Ok(mut v) => {
                v.as_object_mut().unwrap().remove("description");
                rows.push(v);
            }
            Err(e) => rows.push(json!({"task":key,"blockers":[{"code":e.code}]})),
        }
    }
    report["tasks"] = json!(rows);
    report
}

pub fn diagnostics(w: Option<&Workspace>) -> Result<Value> {
    let dir = workspace::home()?.join(".th/schedules");
    let inspected = Inspection::new();
    let mut findings = Vec::new();
    let rows = workspace::registrations(&workspace::config()?)?;
    let mut timers = match native::managed_labels() {
        Ok(timers) => timers,
        Err(e) => {
            findings.push(json!({"code":e.code,"backend":native::backend()}));
            std::collections::BTreeSet::new()
        }
    };
    for entry in store::directories(&dir)? {
        let id = entry.file_name().unwrap().to_string_lossy();
        let registered = rows.iter().any(|r| r.local_id == id.as_ref());
        let local = w.filter(|ws| ws.binding.local_id == id.as_ref());
        let tasks = match store::all(&id) {
            Ok(v) => v,
            Err(e) => {
                findings.push(json!({"local_id":id,"code":e.code}));
                continue;
            }
        };
        for s in tasks {
            if s.grant.is_some() || s.timer_pending {
                timers.remove(&native::label(&id, &s.name));
            }
            let store = Store {
                id: &id,
                name: &s.name,
            };
            let mut report =
                |code: &str| findings.push(json!({"local_id":id,"task":s.name,"code":code}));
            if !registered && (s.timer_pending || s.grant.is_some()) {
                report("ORPHANED_SCHEDULE");
            } else if s.timer_pending {
                report("SCHEDULE_CLEANUP_INCOMPLETE");
            } else if let Some(grant) = &s.grant {
                if let Some(ws) = local {
                    match defined(ws, &s.name, &s)
                        .and_then(|t| details(ws, &store, t, &s, false, &inspected))
                    {
                        Ok(row) => {
                            for blocker in row["blockers"].as_array().unwrap() {
                                report(blocker["code"].as_str().unwrap());
                            }
                        }
                        Err(e) => report(&e.code),
                    }
                } else if native::inspect(&id, &s.name, &s.revision, &grant.cron)
                    .as_deref()
                    .ok()
                    != Some("installed")
                {
                    report("SCHEDULE_TIMER_DRIFT");
                }
            }
        }
    }
    for label in timers {
        findings
            .push(json!({"code":"ORPHANED_SCHEDULE","backend":native::backend(),"label":label}));
    }
    Ok(json!(findings))
}
