//! Team-scoped CLI. Values never enter clap, JSON responses or diagnostics.
mod input;
mod launch;
mod supervise;

use crate::{Error, Result, Workspace, output, schedule, secrets};
use clap::ArgMatches;
pub(crate) use launch::{exit_code, inject};
use serde_json::{Value, json};
use std::{env, io::Write};
use zeroize::Zeroizing;

pub fn handles(id: &str) -> bool {
    id == "run" || id.starts_with("secret.")
}

fn load(w: &Workspace) -> Result<secrets::Table> {
    let _guard = w.read_locked()?;
    secrets::load(w)
}

fn list(w: &Workspace) -> Result<Value> {
    let _guard = w.read_locked()?;
    let mut result = secrets::list(w)?;
    if result["names"].is_array() {
        result["freshness"] = json!("unknown");
    }
    Ok(result)
}

pub fn check(id: &str, w: &Workspace) -> Result<()> {
    if id == "secret.list" {
        return list(w).map(drop);
    }
    let table = load(w)?;
    if id == "run" {
        launch::check(&table)?;
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<()> {
    if th_secrets::valid_name(name) {
        return Ok(());
    }
    let mut error = Error::input(
        "INVALID_SECRET_NAME",
        "Use a portable variable name. Launch controls and TH_* names are reserved. Enter the value separately.",
    );
    // Never echo a pasted assignment or malformed input.
    if name.len() <= 128 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        error.data = json!({"name": name});
    }
    Err(error)
}

fn missing(name: &str) -> Error {
    Error::input(
        "SECRET_NOT_FOUND",
        "Check th secret list for available names.",
    )
    .data(json!({"name": name}))
}

fn same_binding(expected: &str, observed: &str) -> Result<()> {
    if expected != observed {
        return Err(Error::new(
            4,
            "TEAM_MISMATCH",
            "Team access changed during confirmation. Check th whoami and try again.",
        ));
    }
    Ok(())
}

fn reveal(w: &Workspace, name: Option<&str>, interactive: bool) -> Result<Value> {
    let table = load(w)?;
    let mut tty = input::terminal(interactive)?;
    if let Some(name) = name {
        let entry = table.entries.get(name).ok_or_else(|| missing(name))?;
        let value = Zeroizing::new(output::text(&entry.value));
        writeln!(tty, "{}", value.as_str())?;
    } else {
        writeln!(
            tty,
            "Team  {}    Revision  {}",
            output::single_line(&table.team),
            output::single_line(&table.revision)
        )?;
        if table.entries.is_empty() {
            writeln!(tty, "No team variables.")?;
        }
        for (name, entry) in &table.entries {
            let value = Zeroizing::new(output::single_line(&entry.value));
            writeln!(tty, "{name}={}", value.as_str())?;
        }
    }
    Ok(Value::Null)
}

fn write(
    w: &Workspace,
    name: &str,
    deleting: bool,
    apply: bool,
    interactive: bool,
) -> Result<Value> {
    let table = load(w)?;
    let exists = table.entries.contains_key(name);
    if deleting && !exists {
        return Err(missing(name));
    }
    if !interactive && !apply {
        return Err(Error::input(
            "CONFIRMATION_REQUIRED",
            if deleting {
                "Review the team and name in a terminal or authorize deletion with --apply."
            } else {
                "Enter the value privately or authorize a trusted pipe with --stdin --apply."
            },
        ));
    }
    let team = output::text(&table.team);
    let revision = table.revision;
    drop(table.entries);
    let affected = schedule::affected(w, name);
    let collision = env::var_os(name).is_some();
    let value = if apply {
        if deleting { None } else { Some(input::pipe()?) }
    } else {
        let mut tty = input::terminal(interactive)?;
        let verb = if deleting {
            "Delete"
        } else if exists {
            "Replace"
        } else {
            "Create"
        };
        writeln!(
            tty,
            "{verb} {name} for team {team}. Owners and Editors can read the entire table."
        )?;
        if !affected.is_empty() {
            writeln!(
                tty,
                "Affected local tasks  {}",
                output::text(&affected.join(", "))
            )?;
        }
        if collision {
            writeln!(
                tty,
                "Direct launches keep {name} from your environment, even when empty."
            )?;
        }
        let value = if deleting {
            None
        } else {
            Some(input::hidden(&tty, name)?)
        };
        input::confirm(&format!(
            "{verb} {name} for all of {team}? Other devices see this after sync."
        ))?;
        value
    };
    let value_ref = value.as_ref().map(|b| input::validate(b)).transpose()?;
    let _guard = w.read_locked()?;
    // A terminal or pipe can wait through logout, a role change or a new
    // sign-in. Recheck the grant as well as the expected write revision.
    same_binding(&table.binding, &secrets::load(w)?.binding)?;
    let mut result = secrets::change(w, &revision, name, value_ref)?;
    result["affected_tasks"] = json!(affected);
    result["shell_collision"] = json!(collision);
    Ok(result)
}

pub fn execute(op: &str, m: &ArgMatches, w: &Workspace, interactive: bool) -> Result<Value> {
    match op {
        "run" if m.get_flag("dry-run") => {
            let table = load(w)?;
            launch::check(&table)?;
            Ok(launch::report(&table))
        }
        "run" => launch::run(m, load(w)?),
        "secret.list" if m.get_flag("show") => reveal(w, None, interactive),
        "secret.list" => list(w),
        _ => {
            let name = m.get_one::<String>("name").unwrap();
            validate_name(name)?;
            if op == "secret.get" {
                reveal(w, Some(name), interactive)
            } else {
                write(
                    w,
                    name,
                    op == "secret.delete",
                    m.get_flag("apply"),
                    interactive,
                )
            }
        }
    }
}

pub fn diagnose(operation: &str, mut e: Error) -> Error {
    if handles(operation) {
        let stage = match e.code.as_str() {
            "WORKSPACE_REQUIRED" | "NOT_A_WORKSPACE" | "TEAM_REQUIRED" | "TEAM_MISMATCH" => {
                "workspace"
            }
            "INVALID_SECRET_NAME"
            | "CONFIRMATION_REQUIRED"
            | "INVALID_SECRET_VALUE"
            | "PRIVATE_TERMINAL_REQUIRED"
            | "PIPE_REQUIRED"
            | "CANCELLED" => "input",
            _ if matches!(operation, "secret.delete" | "secret.set") => "change",
            _ => "access",
        };
        if e.data.is_null() {
            e.data = json!({});
        }
        if let Some(data) = e.data.as_object_mut() {
            data.entry("stage").or_insert(json!(stage));
            data.entry("started").or_insert(json!(false));
            data.entry("next_action")
                .or_insert_with(|| json!(e.message));
        }
    }
    e
}
