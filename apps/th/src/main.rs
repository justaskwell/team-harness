mod cleanup;
mod cli;
mod identity;
mod output;
mod resources;
mod runtime;
mod schedule;
mod team;
mod update;
mod workspace;

use clap::ArgMatches;
use resources::validate_catalog;
use runtime::{Error, Result, git, page};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, IsTerminal},
    process::ExitCode,
};
use workspace::{Workspace, config, connection, modify_config};

fn execute(m: &ArgMatches) -> Result<Value> {
    let (op, m) = cli::leaf(m);
    let op = op.as_str();
    let interactive = !m.get_flag("non-interactive")
        && !m.get_flag("json")
        && io::stdin().is_terminal()
        && io::stdout().is_terminal();
    let explicit = m.get_one::<String>("workspace").map(String::as_str);
    if explicit.is_some() && matches!(op, "workspace.forget" | "init") {
        return Err(Error::input(
            "INVALID_TARGET",
            "Pass the directory as an argument without --workspace",
        ));
    }
    if let Some(root) = explicit {
        workspace::find(Some(root))?;
    }
    match op {
        "schema" => return cli::schema(m),
        "update" => return update::manual(),
        "cleanup" => return cleanup::run(explicit, m.get_flag("dry-run")),
        "workspace.list" => return workspace::list(m),
        "login" => return identity::run(op, m, None, interactive),
        "workspace.forget" => return workspace::forget(m),
        "init" => return workspace::init(m, interactive),
        _ => {}
    }
    let found = workspace::find(explicit)?;
    if op == "doctor" {
        let mut data = resources::inspect(op, m, found.as_ref())?;
        data["storage"] = workspace::diagnostics(found.as_ref())?;
        data["schedules"] = schedule::diagnostics(found.as_ref())?;
        return Ok(data);
    }
    if matches!(op, "skill.list" | "skill.search" | "skill.show") {
        return resources::inspect(op, m, found.as_ref());
    }
    if op == "status"
        && let Some(id) = m.get_one::<String>("for")
    {
        return readiness(id, found.as_ref());
    }
    if op.starts_with("member.") || matches!(op, "logout" | "whoami") {
        let selector = m.get_one::<String>("team").map(String::as_str);
        let current = match &found {
            Some(w) if w.binding["mode"] == "team" => {
                let bound = w.team()?;
                if selector.is_some()
                    && connection(selector)?["connection_id"] != bound["connection_id"]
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
        return identity::run(op, m, Some(&current), interactive);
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
    if matches!(op, "skill.install" | "skill.uninstall") {
        let _guard = (!m.get_flag("dry-run")).then(|| w.locked()).transpose()?;
        return resources::links::run(op, m, &w.root, interactive);
    }
    if op.starts_with("schedule.") {
        return schedule::run(op, m, w, interactive);
    }
    let inspect = matches!(
        op,
        "diff" | "repo.show" | "repo.list" | "repo.search" | "repo.status"
    ) || (op == "status" && !m.contains_id("request"))
        || (op == "sync" && m.get_flag("dry-run"));
    let _guard = if inspect {
        w.read_locked()?
    } else {
        w.locked()?
    };
    if op.starts_with("repo.") {
        return resources::repo(op, m, &w.root);
    }
    let mut result = if w.binding["mode"] == "personal" {
        resources::personal(op, m, &w.root)?
    } else {
        team::run(op, m, &w.root, &w.team()?, interactive)?
    };
    if result.is_object() {
        if w.binding["mode"] == "team"
            && matches!(op, "status" | "diff")
            && result.get("items").is_some()
        {
            result["scope"] = json!("shared_paths");
        }
        result["workspace"] = json!(w.root);
        result["local_id"] = w.binding["local_id"].clone();
    }
    Ok(result)
}
fn readiness(id: &str, w: Option<&Workspace>) -> Result<Value> {
    if !cli::known(id) {
        return Err(Error::input(
            "UNKNOWN_OPERATION",
            "Use an operation ID from th schema --index",
        ));
    }
    let mut blockers = Vec::new();
    let mut action = None;
    let mut unknown = false;
    let needs_root = matches!(
        id,
        "publish" | "sync" | "diff" | "status" | "skill.install" | "skill.uninstall"
    ) || id.starts_with("repo.")
        || id.starts_with("schedule.");
    let auth = cli::authority(id);
    if needs_root && w.is_none() {
        blockers.push(json!({"code":"WORKSPACE_REQUIRED","requires_user":false}));
        action = Some("workspace.list");
    } else if id == "schedule.enable"
        && let Err(e) = schedule::readiness()
    {
        blockers.push(json!({"code":e.code,"requires_user":true}));
        action = Some("doctor");
    } else if id == "update" && !update::managed() {
        blockers.push(json!({"code":"UNMANAGED_INSTALL","requires_user":false}));
    } else if id == "publish"
        && let Some(w) = w
        && w.binding["mode"] == "team"
        && let Err(e) = team::publication_blocker(w)
    {
        unknown = e.exit == 1;
        blockers
            .push(json!({"code":e.code,"request_id":e.data["request_id"],"requires_user":false}));
        action = Some(if e.code == "ALIGNMENT_REQUIRED" {
            "sync"
        } else {
            "status"
        });
    } else if matches!(auth, "member" | "owner" | "editor" | "connection") {
        let bound = match w {
            Some(w) => w.team(),
            None => connection(None),
        };
        match bound.and_then(|t| identity::verified(&t)) {
            Ok(v) if v["verified"] == false => unknown = true,
            Ok(v) => {
                let role = v["role"].as_str().unwrap_or_default().to_ascii_lowercase();
                if (auth == "owner" && role != "owner")
                    || (auth == "editor" && !matches!(role.as_str(), "editor" | "owner"))
                    || (id == "member.leave" && role == "owner")
                {
                    blockers.push(json!({"code":"ROLE_REQUIRED","requires_user":true}));
                } else if role.is_empty() {
                    unknown = true;
                }
            }
            Err(e) => {
                unknown = !matches!(e.exit, 2..=4);
                if e.code == "LOGIN_REQUIRED" {
                    action = Some("login");
                }
                blockers.push(json!({"code":e.code,"requires_user":e.exit==3}));
            }
        }
    }
    if unknown && blockers.is_empty() {
        blockers.push(json!({"code":"UNVERIFIED","requires_user":false}));
    }
    Ok(
        json!({"operation":id,"prerequisites_met":(!unknown).then_some(blockers.is_empty()),"blockers":blockers,"next_action":action,"authority":auth}),
    )
}
fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "__schedule-exec") {
        return schedule::launch(&args[2..]);
    }
    if args.get(1).is_some_and(|a| a == "__schedule-worker") {
        if let [_, _, id, task, revision] = &args[..] {
            return match schedule::worker(
                &id.to_string_lossy(),
                &task.to_string_lossy(),
                &revision.to_string_lossy(),
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => ExitCode::from(e.exit),
            };
        }
        return ExitCode::from(2);
    }
    let machine = args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");
    if update::startup(&args) {
        return ExitCode::SUCCESS;
    }
    let result = match cli::cli().try_get_matches_from(args) {
        Ok(m) => {
            update::schedule(&cli::leaf(&m).0);
            execute(&m)
        }
        Err(e) if !machine || e.exit_code() == 0 => {
            let _ = e.print();
            return ExitCode::from(u8::try_from(e.exit_code()).unwrap_or(2));
        }
        Err(e) if e.kind() == clap::error::ErrorKind::ArgumentConflict => {
            Err(cli::argument_conflict(&e))
        }
        Err(_) => Err(Error::input(
            "INVALID_ARGUMENT",
            "Check the installed command with th schema --index --json",
        )),
    };
    match result {
        Ok(v) => {
            if machine {
                println!("{}", json!({"status":"ok","data":v}));
            } else {
                print!("{}", output::human(v));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            if machine {
                println!("{}", e.response());
            } else {
                eprintln!("{}: {}", e.code, e.message);
                if !e.data.is_null() {
                    eprint!("{}", output::human(e.data));
                }
            }
            ExitCode::from(e.exit)
        }
    }
}
