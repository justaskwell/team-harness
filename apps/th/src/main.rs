mod agent;
mod cleanup;
mod cli;
mod daemon;
mod guidance;
mod identity;
mod job;
mod output;
mod resources;
mod review;
mod runtime;
mod schedule;
mod secret_commands;
mod secrets;
mod team;
mod update;
mod workspace;

use clap::ArgMatches;
use runtime::{Error, Result, git, page};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, IsTerminal},
    process::ExitCode,
};
use workspace::{Workspace, config, connection, modify_config};

fn doctor(m: &ArgMatches, found: Option<&Workspace>) -> Result<Value> {
    let mut data = resources::inspect("doctor", m, found)?;
    if let Some(name) = m.get_one::<String>("skill") {
        data["schedule"] = schedule::skill_diagnostics(found, name);
        if let Some(w) = found.filter(|w| w.binding.mode == "team") {
            data["secret_requirements"] = secrets::requirements(w, name);
        }
        return Ok(data);
    }
    data["storage"] = workspace::diagnostics()?;
    data["schedules"] = schedule::diagnostics(found)?;
    Ok(data)
}

fn execute(m: &ArgMatches) -> Result<Value> {
    let (op, m) = cli::leaf(m);
    let op = op.as_str();
    let interactive = !m.get_flag("non-interactive")
        && !m.get_flag("json")
        && io::stdin().is_terminal()
        && io::stdout().is_terminal();
    let explicit = m.get_one::<String>("workspace").map(String::as_str);
    if explicit.is_some() && !cli::allows_workspace(op) {
        return Err(Error::input(
            "INVALID_TARGET",
            "This command does not accept --workspace",
        ));
    }
    match op.split_once('.') {
        Some(("job", "routes")) => return Ok(job::routes()),
        Some(("daemon", _)) => return daemon::control(op),
        Some(("agent", _)) => return agent::execute(op, m, interactive),
        _ => (),
    }
    if op == "status"
        && let Some(id) = m.get_one::<String>("for")
        && (id == "job.routes" || id.starts_with("agent.") || id.starts_with("daemon."))
    {
        if explicit.is_some() {
            return Err(Error::input(
                "INVALID_TARGET",
                "User services and agent operations do not take --workspace",
            ));
        }
        return readiness(id, None);
    }
    let find = match op.split_once('.') {
        Some(("schedule", _)) => workspace::find_schedule,
        _ => workspace::find,
    };
    if let Some(root) = explicit {
        find(Some(root))?;
    }
    match op {
        "operator.seed" => return workspace::template::seed(m),
        "operator.bootstrap" => return identity::bootstrap(m, interactive),
        "schema" => return cli::schema(m),
        "update" => return update::manual(),
        "cleanup" => return cleanup::run(explicit, m.get_flag("dry-run")),
        "workspace.list" => return workspace::list(m),
        "login" => return identity::run(op, m, None, interactive),
        "workspace.forget" => return workspace::forget(m),
        "init" => return workspace::init(m, interactive),
        _ => {}
    }
    let found = find(explicit)?;
    if op == "doctor" {
        return doctor(m, found.as_ref());
    }
    if matches!(op, "skill.list" | "skill.search" | "skill.show") {
        return resources::inspect(op, m, found.as_ref());
    }
    if op == "status"
        && let Some(id) = m.get_one::<String>("for")
    {
        let mut report = readiness(id, found.as_ref())?;
        if secret_commands::handles(id)
            && let Some(info) = found.as_ref().and_then(secrets::status)
        {
            report["secrets"] = info;
        }
        return Ok(report);
    }
    if op.starts_with("member.") || matches!(op, "logout" | "whoami") {
        let selector = m.get_one::<String>("team").map(String::as_str);
        let current = match &found {
            Some(w) if w.binding.mode == "team" => {
                let bound = w.team()?;
                if selector.is_some() && connection(selector)?.connection_id != bound.connection_id
                {
                    return Err(Error::new(
                        4,
                        "TEAM_MISMATCH",
                        "Selected team differs from this workspace",
                    ));
                }
                bound
            }
            Some(_) if selector.is_none() => {
                return Err(Error::input(
                    "TEAM_REQUIRED",
                    "Use --team outside a bound team workspace",
                ));
            }
            _ => connection(selector)?,
        };
        return identity::run(op, m, Some(&current.record), interactive);
    }
    let w = found.ok_or_else(|| {
        Error::input(
            "WORKSPACE_REQUIRED",
            "Use th init <directory> or select an existing root with --workspace",
        )
    })?;
    workspace_op(op, m, &w, interactive)
}
fn workspace_op(op: &str, m: &ArgMatches, w: &Workspace, interactive: bool) -> Result<Value> {
    if op.starts_with("job.") {
        return job::run(op, m, w);
    }
    if op == "workspace.fill" {
        let dry = m.get_flag("dry-run");
        let _guard = if dry { w.read_locked()? } else { w.locked()? };
        return workspace::template::apply(&w.root, dry);
    }
    if matches!(op, "skill.install" | "skill.uninstall") {
        let _guard = (!m.get_flag("dry-run")).then(|| w.locked()).transpose()?;
        return resources::links::run(op, m, &w.root, interactive);
    }
    if op.starts_with("schedule.") {
        return schedule::run(op, m, w, interactive);
    }
    if secret_commands::handles(op) {
        return secret_commands::execute(op, m, w, interactive);
    }
    let inspect = matches!(
        op,
        "diff" | "repo.show" | "repo.list" | "repo.search" | "repo.status"
    ) || (op == "status" && !m.contains_id("request"))
        || (matches!(op, "sync" | "publish") && m.get_flag("dry-run"));
    let guard = if matches!(op, "sync" | "diff") && w.task_context() {
        w.scheduled_lock(!inspect)?
    } else if inspect {
        w.read_locked()?
    } else {
        w.locked()?
    };
    if op.starts_with("repo.") {
        return resources::repo(op, m, &w.root);
    }
    let adopting =
        op == "sync" && w.binding.mode == "team" && !inspect && !m.get_flag("fetch-only");
    let prior = (adopting && interactive).then(|| schedule::renew::current(w));
    let mut result = if w.binding.mode == "personal" {
        resources::personal(op, m, &w.root)?
    } else {
        team::run(op, m, &w.root, &w.team()?, interactive)?
    };
    if op == "status"
        && result["requests"].is_array()
        && let Some(info) = secrets::status(w)
    {
        result["secrets"] = info;
    }
    if adopting && result["secrets"].is_object() {
        result["secrets"]["schedules"] = schedule::secrets_status(w);
    }
    if adopting && result["changed"] == true {
        schedule::renew::after_sync(w, guard, prior.as_ref(), &mut result);
    }
    if result.is_object() {
        if w.binding.mode == "team"
            && matches!(op, "status" | "diff")
            && result.get("items").is_some()
        {
            result["scope"] = json!("shared_paths");
        }
        result["workspace"] = json!(w.root);
        result["local_id"] = json!(w.binding.local_id);
    }
    Ok(result)
}
#[derive(Default)]
struct Readiness {
    blockers: Vec<Value>,
    action: Option<String>,
    blocked: bool,
}
impl Readiness {
    fn add(&mut self, code: &str, user: bool, next: Option<&str>, known: bool) {
        self.blockers
            .push(json!({"code":code,"requires_user":user}));
        self.blocked |= known;
        if self.action.is_none() {
            self.action = next.map(str::to_owned);
        }
    }

    fn authority(&mut self, id: &str, auth: &str, w: Option<&Workspace>) {
        let mut denied = false;
        if needs_root(id) && w.is_none() {
            self.add("WORKSPACE_REQUIRED", false, Some("workspace.list"), true);
        } else if secret_commands::handles(id)
            && let Some(w) = w
            && let Err(e) = secret_commands::check(id, w)
        {
            let next = match e.code.as_str() {
                "TEAM_REQUIRED" => "workspace.list",
                "LOGIN_REQUIRED" => "login",
                _ => "sync",
            };
            self.add(&e.code, e.exit == 3, Some(next), true);
        } else if matches!(id, "secret.get" | "secret.list" | "run") {
            // Cached access is deliberately usable when the team service is offline.
            if id == "secret.get" {
                self.add("PRIVATE_TERMINAL_REQUIRED", true, None, true);
            }
        } else if matches!(auth, "member" | "owner" | "editor" | "connection") {
            let bound = match w {
                Some(w) => w.team(),
                None => connection(None),
            };
            match bound.and_then(|t| identity::verified(&t.record)) {
                Ok(v) => {
                    let role = v["role"].as_str().unwrap_or_default().to_ascii_lowercase();
                    if v["verified"] != true || role.is_empty() {
                        self.add("UNVERIFIED", false, None, false);
                    } else {
                        denied = (auth == "owner" && role != "owner")
                            || (auth == "editor" && !matches!(role.as_str(), "editor" | "owner"))
                            || (id == "member.leave" && role == "owner");
                    }
                }
                Err(e) => {
                    let next = match e.code.as_str() {
                        "LOGIN_REQUIRED" => Some("login"),
                        "TEAM_REQUIRED" => Some("workspace.list"),
                        _ => None,
                    };
                    self.add(&e.code, e.exit == 3, next, matches!(e.exit, 2..=4));
                }
            }
        }
        if denied {
            self.add("ROLE_REQUIRED", true, None, true);
        }
    }
}
fn needs_root(id: &str) -> bool {
    matches!(
        id,
        "workspace.fill"
            | "publish"
            | "sync"
            | "diff"
            | "status"
            | "skill.install"
            | "skill.uninstall"
    ) || id.starts_with("repo.")
        || id.starts_with("schedule.")
        || (id.starts_with("job.") && id != "job.routes")
        || secret_commands::handles(id)
}
fn readiness(id: &str, w: Option<&Workspace>) -> Result<Value> {
    if !cli::known(id) {
        return Err(Error::input(
            "UNKNOWN_OPERATION",
            "Use an operation ID from th schema --index",
        ));
    }
    let mut report = Readiness::default();
    let auth = cli::authority(id);
    if auth == "operator" {
        report.add("PRIVATE_TERMINAL_REQUIRED", true, None, true);
    }
    report.authority(id, auth, w);
    if id == "publish"
        && let Some(w) = w
        && w.binding.mode == "team"
    {
        match team::publication_blockers(w) {
            Ok(pending) => {
                for e in pending {
                    report.add(
                        &e.code,
                        false,
                        Some(if e.code == "ALIGNMENT_REQUIRED" {
                            "sync"
                        } else {
                            "status"
                        }),
                        true,
                    );
                    if !e.data["request_id"].is_null() {
                        report.blockers.last_mut().unwrap()["request_id"] =
                            e.data["request_id"].clone();
                    }
                }
            }
            Err(e) if e.code == "LOGIN_REQUIRED" => {}
            Err(e) => report.add(&e.code, false, Some("doctor"), e.exit != 1),
        }
    }
    if matches!(id, "schedule.run" | "schedule.enable")
        && let Some(w) = w
        && workspace::state(&w.root)
            .join("adoption.json")
            .try_exists()?
    {
        report.add("ALIGNMENT_REQUIRED", false, Some("sync"), true);
    }
    if id.starts_with("agent.")
        && let Err(e) = agent::readiness(id)
    {
        let next = match e.code.as_str() {
            _ if id == "agent.handoff" => "th agent handoff --help",
            "AGENT_HOST_PERMISSION_REQUIRED"
            | "AGENT_HOST_STATE_UNAVAILABLE"
            | "AGENT_HOST_UNSUPPORTED" => &e.message,
            _ => "agent.find",
        };
        let unknown = e.code == "CLAUDE_HANDOFF_TARGET_REQUIRED";
        report.add(&e.code, !unknown, Some(next), !unknown);
    }
    if id.starts_with("daemon.")
        && id != "daemon.status"
        && let Err(e) = daemon::available(id)
    {
        report.add(&e.code, true, Some("daemon.status"), true);
    }
    if id == "update" && !update::managed() {
        report.add("UNMANAGED_INSTALL", false, Some("doctor"), true);
    }
    let Readiness {
        blocked,
        blockers,
        action,
    } = report;
    Ok(
        json!({"operation":id,"prerequisites_met":(blocked || blockers.is_empty()).then_some(!blocked),"blockers":blockers,"next_action":action,"authority":auth}),
    )
}
fn internal(args: &[std::ffi::OsString]) -> ExitCode {
    let finish = |r: Result<()>| r.map_or_else(|e| ExitCode::from(e.exit), |()| ExitCode::SUCCESS);
    match args {
        [_, op] if op == "__schedule-watch" => schedule::watch(),
        [_, op] if op == "__daemon" => daemon::serve().unwrap_or_else(|e| ExitCode::from(e.exit)),
        [_, op, id, attempt] if op == "__agent-worker" => finish(agent::worker(
            &id.to_string_lossy(),
            &attempt.to_string_lossy(),
        )),
        [_, op, rest @ ..] if op == "__schedule-exec" => schedule::launch(rest),
        [_, op, id, task, revision, due] if op == "__schedule-worker" => finish(schedule::worker(
            &id.to_string_lossy(),
            &task.to_string_lossy(),
            &revision.to_string_lossy(),
            &due.to_string_lossy(),
        )),
        _ => ExitCode::from(2),
    }
}
fn is_job(args: &[std::ffi::OsString]) -> bool {
    let mut words = args.iter().skip(1);
    while let Some(arg) = words.next() {
        if arg == "--workspace" {
            words.next();
        } else if !arg.as_encoded_bytes().starts_with(b"-") {
            return arg == "job";
        }
    }
    false
}
fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().collect();
    if args
        .get(1)
        .is_some_and(|s| s != "__prepare-update" && s.as_encoded_bytes().starts_with(b"__"))
    {
        return internal(&args);
    }
    let machine = args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");
    let dry = args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--dry-run");
    let inspect = is_job(&args)
        || dry
        || args.iter().take_while(|a| *a != "--").any(|a| {
            a == "--quiet"
                || a == "--review"
                || a == "--for"
                || a.as_encoded_bytes().starts_with(b"--for=")
        });
    if !inspect && update::startup(&args) {
        return ExitCode::SUCCESS;
    }
    let mut operation = String::new();
    let result = match cli::cli().try_get_matches_from(&args) {
        Ok(m) => {
            let (id, command) = cli::leaf(&m);
            operation = id;
            match agent::agent_stdio(&operation, command) {
                Some(Ok(())) => return ExitCode::SUCCESS,
                Some(Err(e)) if e.code == "ARGUMENT_CONFLICT" => Err(e),
                Some(Err(_)) => return ExitCode::FAILURE,
                None => {
                    if !inspect && !secret_commands::handles(&operation) {
                        update::schedule(&operation);
                    }
                    execute(&m).map(|mut data| {
                        if dry {
                            data["mode"] = json!("dry_run");
                        }
                        data
                    })
                }
            }
        }
        Err(e)
            if e.exit_code() != 0
                && let Some(err) = cli::private_input_error(&args) =>
        {
            Err(err)
        }
        Err(e) if !machine || e.exit_code() == 0 => {
            let _ = e.print();
            if e.exit_code() != 0 && dry {
                eprintln!(
                    "Use --review for a saved review. See th schema <operation> --json for supported forms."
                );
            }
            return ExitCode::from(u8::try_from(e.exit_code()).unwrap_or(2));
        }
        Err(e) if e.kind() == clap::error::ErrorKind::ArgumentConflict => {
            Err(cli::argument_conflict(&e))
        }
        Err(_) => Err(Error::input(
            "INVALID_ARGUMENT",
            "Check command help or th schema <operation> --json for supported arguments.",
        )),
    };
    match result {
        Ok(v) => {
            if machine {
                println!("{}", json!({"status":"ok","data":v}));
            } else {
                print!("{}", output::list(&operation, v));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            let exit = secret_commands::exit_code(&e);
            if machine {
                println!("{}", secret_commands::diagnose(&operation, e).response());
            } else {
                eprintln!("{}: {}", e.code, e.message);
                if !e.data.is_null() {
                    eprint!("{}", output::error_details(&e.code, e.data));
                }
            }
            ExitCode::from(exit)
        }
    }
}
