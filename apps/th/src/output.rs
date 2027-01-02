//! Present the same facts on a terminal without making people read the JSON envelope.
mod skills;
use serde_json::Value;
use std::fmt::Write;
use unicode_width::UnicodeWidthStr;

pub fn text(value: &str) -> String {
    escape(value, true)
}
pub fn single_line(value: &str) -> String {
    escape(value, false)
}
fn escape(value: &str, multiline: bool) -> String {
    let mut safe = String::with_capacity(value.len());
    for ch in value.chars() {
        if (ch.is_control() && !(multiline && matches!(ch, '\n' | '\t')))
            || matches!(ch,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        {
            safe.extend(ch.escape_default());
        } else {
            safe.push(ch);
        }
    }
    safe
}
fn render(out: &mut String, depth: usize, key: &str, value: &Value) {
    let prefix = "  ".repeat(depth);
    let label = escape(key, false).replace('_', " ");
    match value {
        Value::Array(v) if !v.is_empty() => {
            let _ = writeln!(out, "{prefix}{label} ({})", v.len());
            for (i, item) in v.iter().enumerate() {
                render(out, depth + 1, &format!("[{}]", i + 1), item);
            }
        }
        Value::Object(fields) if key.starts_with('[') && fields.contains_key("workspace_link") => {
            let name = text(value["name"].as_str().unwrap_or_default());
            let state = value["installation"].as_str().unwrap_or_default();
            let scope = if value["workspace_link"] == true {
                "this workspace"
            } else {
                ""
            };
            let warning = if value["conflict"] == true && state != "conflict" {
                "conflict"
            } else {
                ""
            };
            let labels = [state, scope, warning]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            let source = text(value["source"].as_str().unwrap_or_default());
            let _ = writeln!(out, "{prefix}{name} [{labels}]  {source}");
        }
        Value::Object(fields) => {
            if !key.is_empty() {
                let _ = writeln!(out, "{prefix}{label}");
            }
            for (k, v) in fields {
                if !v.is_null() {
                    render(out, depth + usize::from(!key.is_empty()), k, v);
                }
            }
        }
        Value::String(s) if s.contains('\n') => {
            let _ = writeln!(out, "{prefix}{label}");
            for line in text(s).lines() {
                let _ = writeln!(out, "{prefix}  {line}");
            }
        }
        Value::String(s) => {
            let _ = writeln!(out, "{prefix}{label}  {}", text(s));
        }
        _ => {
            let _ = writeln!(out, "{prefix}{label}  {value}");
        }
    }
}
fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
    {
        return s.to_owned();
    }
    format!("'{}'", escape(s, false).replace('\'', "'\\''"))
}

fn command_line(args: &[Value]) -> String {
    args.iter()
        .filter_map(Value::as_str)
        .map(quote)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn error_details(code: &str, data: Value) -> String {
    match code {
        "INVALID_ARGUMENT" if data["stage"] == "input" => String::new(),
        "RECEIPT_PENDING" => String::new(),
        "ALIGNMENT_PENDING" => format!(
            "Local update blocked by {}.\n",
            cell(&data["blocker"]["code"])
        ),
        "VERSION_REQUIRED" => format!("File  {}\n", cell(&data["path"])),
        "TEAM_VERSION_CHANGED" if data["paths"].is_array() => {
            human(serde_json::json!({"paths":data["paths"]}))
        }
        _ => human(data),
    }
}

pub fn human(mut value: Value) -> String {
    let mut out = String::new();
    let focused = value["name"].is_string();
    if let Some(fields) = value.as_object_mut()
        && fields.get("skills").is_some_and(Value::is_array)
        && let Some(Value::Array(rows)) = fields.remove("skills")
    {
        skills::doctor(&mut out, &rows, focused);
    }
    match value["mode"].as_str() {
        Some("dry_run") => out.push_str("Dry run, nothing saved\n"),
        Some("review") => out.push_str("Review saved\n"),
        _ => (),
    }
    if let Some(args) = value.get_mut("confirm_command")
        && let Some(command) = args.as_array()
    {
        *args = Value::String(command_line(command));
    }
    if matches!(value["mode"].as_str(), Some("review" | "dry_run")) && value["patch"].is_string() {
        out.push_str(&publication(&value));
        if let Some(command) = value.get("confirm_command") {
            render(&mut out, 0, "confirm_command", command);
        }
    } else {
        render(&mut out, 0, "", &value);
    }
    out
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::String(v) => single_line(v),
        v => v.to_string(),
    }
}

fn login(data: &Value) -> String {
    let alias = data["team"].as_str().unwrap_or_default();
    let mut out = format!(
        "Signed in to {} as {} ({}).\n",
        cell(&data["team"]),
        cell(&data["account_id"]),
        cell(&data["role"])
    );
    secrets_status(&mut out, &data["secrets"]);
    let Ok(rows) = crate::config().and_then(|c| crate::workspace::registrations(&c)) else {
        out.push_str("Run th workspace list to find your workspace.\n");
        return out;
    };
    let mut known = false;
    for row in rows
        .iter()
        .filter(|r| r.connection_id.as_deref() == data["connection_id"].as_str())
    {
        known = true;
        if row.path.is_dir() {
            let _ = writeln!(
                out,
                "Workspace  {}",
                escape(&row.path.display().to_string(), false)
            );
        } else {
            let _ = writeln!(
                out,
                "Workspace unavailable at {}. Check th workspace list.",
                escape(&row.path.display().to_string(), false)
            );
        }
    }
    if !known {
        let folder = if th_resources::valid_name(alias) {
            alias
        } else {
            "team"
        };
        let _ = writeln!(
            out,
            "To start in a new directory, run th init ~/{} --team {}",
            quote(folder),
            quote(alias)
        );
    }
    out
}

fn team_status(data: &Value) -> String {
    let mut out = String::new();
    let root = data["workspace"]
        .as_str()
        .map_or(String::new(), |p| format!(" --workspace {}", quote(p)));
    let mut pending = false;
    for request in data["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["status"] == "pending")
    {
        pending = true;
        out.push_str("Publication unconfirmed. ");
        if request["reason"] == "base_current"
            && data["latest"].is_string()
            && data["latest"] == request["base"]
            && data["remote_error"].is_null()
            && data["notices"].as_array().is_some_and(Vec::is_empty)
            && let Some(id) = request["preview_id"].as_str()
        {
            let _ = writeln!(
                out,
                "To continue only the original request, run th{root} publish --confirm {}",
                quote(id)
            );
        } else if data["remote_error"].is_null() {
            let _ = writeln!(
                out,
                "Check again with th{root} status before sending again."
            );
        }
    }
    let mut conflict = false;
    for notice in data["notices"].as_array().into_iter().flatten() {
        if notice["code"] == "TEAM_VERSION_CHANGED" {
            conflict = true;
            let _ = writeln!(
                out,
                "The team version changed. Local edits were kept. Run th{root} sync before publishing again."
            );
            for path in notice["paths"].as_array().into_iter().flatten() {
                let _ = writeln!(out, "  {}", cell(path));
            }
        }
    }
    if data["alignment_pending"].is_string() {
        let _ = writeln!(
            out,
            "Published successfully. Run th{root} sync to finish updating this workspace."
        );
    } else if data["adoption_pending"] == true || data["base"].is_null() {
        let _ = writeln!(
            out,
            "Workspace update incomplete. Run th{root} sync to resume."
        );
    } else if !pending && !conflict && data["latest"].is_string() && data["latest"] != data["base"]
    {
        let _ = writeln!(
            out,
            "Team updates available. Run th{root} sync to get them."
        );
    }
    if let Some(code) = data["remote_error"].as_str() {
        if matches!(
            code,
            "LOGIN_REQUIRED" | "TEAM_ACCESS_REQUIRED" | "ACCESS_DENIED"
        ) {
            let _ = writeln!(out, "Check team access with th{root} whoami.");
        } else {
            let _ = writeln!(
                out,
                "Could not reach the team. Reconnect and run th{root} status."
            );
        }
    }
    secrets_status(&mut out, &data["secrets"]);
    local_changes(&mut out, data, &root);
    out
}

fn local_changes(out: &mut String, data: &Value, root: &str) {
    if let Some(path) = data["workspace"].as_str() {
        let _ = writeln!(out, "Workspace  {}", escape(path, false));
    }
    if let Some(items) = data["items"].as_array() {
        if items.is_empty() {
            out.push_str("No local changes to share.\n");
        } else {
            let _ = writeln!(out, "Local changes ({})", data["total_items"]);
            for row in items {
                let _ = writeln!(
                    out,
                    "  {}  {}{}",
                    cell(&row["change"]),
                    cell(&row["path"]),
                    if row["staged"] == true {
                        " (staged)"
                    } else {
                        ""
                    }
                );
            }
            if let Some(cursor) = data["next_cursor"].as_str() {
                let _ = writeln!(
                    out,
                    "More changes: th{root} status --cursor {}",
                    quote(cursor)
                );
            }
        }
    }
}

pub fn task_prompt(data: &Value) -> String {
    let plan = &data["plan"];
    let inputs = &plan["inputs"];
    let timing = if plan["execution"] == "once" {
        "Run once. The schedule will stay unchanged.".to_owned()
    } else {
        format!(
            "Repeat {}. Next run {}",
            crate::schedule::timing(plan["cron"].as_str().unwrap_or_default()),
            cell(&data["next_run_at"])
        )
    };
    let mut out = format!(
        "{}  {timing}\nWorkspace  {}\nDirectory  {}\nCommand  {}\nProgram  {}    Timeout  {}s\n",
        cell(&data["task"]),
        cell(&data["workspace"]),
        cell(&inputs["cwd"]),
        command_line(inputs["argv"].as_array().unwrap()),
        cell(&inputs["program"]),
        plan["timeout"]
    );
    if plan["execution"] != "once" && data["daemon"]["daemon_ready"] != true {
        out.push_str("Dispatch needs the user service. Approval alone leaves it stopped.\n");
    }
    let secrets = &plan["secrets"];
    if secrets.is_object() {
        let _ = writeln!(
            out,
            "Team  {}    Revision  {}\nAll team variables  {}\n{}",
            cell(&secrets["team"]),
            cell(&secrets["revision"]),
            names(&secrets["names"]),
            cell(&secrets["warning"])
        );
    }
    out
}

fn schedule_guidance(out: &mut String, row: &Value) {
    for blocker in row["blockers"].as_array().into_iter().flatten() {
        if let Some(args) = blocker["next_command"].as_array() {
            if matches!(
                blocker["code"].as_str(),
                Some("DAEMON_NOT_READY" | "SCHEDULE_NOT_LOADED")
            ) {
                let _ = writeln!(
                    out,
                    "{} is awaiting dispatch. Check the service with th daemon status. Next step  {}",
                    cell(&row["task"]),
                    command_line(args)
                );
                continue;
            }
            let _ = writeln!(
                out,
                "{} is paused because its inputs or workspace changed. To authorize it again, run {}",
                cell(&row["task"]),
                command_line(args)
            );
        }
    }
}

pub fn renew_prompt(rows: &[Value]) -> String {
    let mut out = String::from("Team files updated. Review changes to recurring tasks:\n");
    for row in rows.iter().filter(|r| r["previous_timeout"].is_number()) {
        let _ = writeln!(
            out,
            "  {}  {}",
            cell(&row["task"]),
            command_line(row["run"].as_array().unwrap())
        );
        let cron = |key: &str| crate::schedule::timing(row[key].as_str().unwrap());
        let _ = write!(out, "    Schedule  ");
        if row["previous_cron"] != row["cron"] {
            let _ = write!(out, "{} -> ", cron("previous_cron"));
        }
        let _ = write!(out, "{}    Timeout  ", cron("cron"));
        if row["previous_timeout"] != row["timeout"] {
            let _ = write!(out, "{}s -> ", row["previous_timeout"]);
        }
        let _ = writeln!(out, "{}s", row["timeout"]);
        for path in row["changed_files"].as_array().into_iter().flatten() {
            let _ = writeln!(out, "    {}", cell(path));
        }
    }
    out.push_str("Continue running the listed tasks with the updated packages? [y/N]");
    out
}

fn names(list: &Value) -> String {
    let items = list
        .as_array()
        .into_iter()
        .flatten()
        .map(cell)
        .collect::<Vec<_>>();
    if items.is_empty() {
        "(none)".into()
    } else {
        items.join(", ")
    }
}

fn secrets_status(out: &mut String, data: &Value) {
    match data["status"].as_str() {
        Some("cached") => {
            let _ = writeln!(
                out,
                "Team Secrets  revision {}    Access last checked {}    Remote freshness unknown",
                cell(&data["revision"]),
                cell(&data["checked_at"])
            );
        }
        Some("ready") => {
            let _ = writeln!(
                out,
                "Team Secrets ready. Revision  {}",
                cell(&data["revision"])
            );
        }
        Some("viewer") => out.push_str("Team Secrets  Viewer access to declared gaps only.\n"),
        Some("unavailable") if data["code"].is_null() => {
            out.push_str("Team Secrets unavailable. Check the connection and OS key store, then run th sync.\n");
        }
        Some("unavailable") => {
            let _ = writeln!(
                out,
                "Could not refresh team Secrets ({}). Check access and run th sync.",
                cell(&data["code"])
            );
        }
        Some("denied" | "signed_out" | "suspended") => {
            out.push_str("Team Secrets access disabled.\n");
        }
        _ => {}
    }
    if data["rotation_recommended"] == true {
        out.push_str("Rotate previously accessible credentials at their issuers. Offline copies may still work.\n");
    }
    for task in data["schedules"].as_array().into_iter().flatten() {
        if task["status"] == "current" {
            continue;
        }
        let _ = writeln!(
            out,
            "{}  {} ({})",
            cell(&task["task"]),
            cell(&task["status"]),
            cell(&task["code"])
        );
        for key in ["added", "removed", "recreated"] {
            let changed = &task["secrets"][key];
            if changed.as_array().is_some_and(|v| !v.is_empty()) {
                let _ = writeln!(out, "  {key}  {}", names(changed));
            }
        }
        if let Some(args) = task["next_command"].as_array() {
            let _ = writeln!(out, "Review with {}", command_line(args));
        }
    }
}

fn secret_output(op: &str, data: &Value) -> Option<String> {
    let mut out = String::new();
    match op {
        // Private reads already wrote to the controlling terminal.
        "secret.get" | "secret.list" if data.is_null() => {}
        "secret.list" if !data["names"].is_array() => {
            let _ = writeln!(
                out,
                "Team  {}    Viewer access\nDeclared  {}",
                cell(&data["team"]),
                names(&data["declarations"])
            );
            if data["missing"].is_array() {
                let _ = writeln!(out, "Missing  {}", names(&data["missing"]));
            } else {
                out.push_str("Missing declarations unknown. A current report is required.\n");
            }
            out.push_str("Only Owners and Editors can read, change or use team Secrets.\n");
        }
        "run" | "secret.list" => {
            let _ = writeln!(
                out,
                "Team  {}    Revision  {}\nAccess last checked  {}    Remote freshness unknown\nAll team variables  {}",
                cell(&data["team"]),
                cell(&data["revision"]),
                cell(&data["checked_at"]),
                names(&data["names"])
            );
            if op == "run" {
                let _ = writeln!(
                    out,
                    "Existing environment values kept instead of team values  {}\nPreview only. The program and its descendants can read every injected value.",
                    names(&data["collisions"])
                );
            }
        }
        "secret.set" | "secret.delete" => {
            let _ = writeln!(
                out,
                "{}  {}    Team  {}    Revision  {}\nOther devices see this change after sync.",
                if op == "secret.delete" {
                    "Deleted"
                } else {
                    "Saved"
                },
                cell(&data["name"]),
                cell(&data["team"]),
                cell(&data["revision"])
            );
            if data["local_updated"] == false {
                out.push_str("Saved remotely. Run th sync to refresh this device before use.\n");
            }
            if data["affected_tasks"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
            {
                let _ = writeln!(
                    out,
                    "Affected local tasks  {}",
                    names(&data["affected_tasks"])
                );
            }
            if data["shell_collision"] == true {
                out.push_str("Direct launches keep the existing environment value, including an empty string.\n");
            }
        }
        "member.role" | "member.remove" if data["rotation_recommended"] == true => {
            out.push_str(&human(data.clone()));
            secrets_status(&mut out, data);
        }
        _ => return None,
    }
    Some(out)
}

fn finished_task(data: &Value) -> String {
    let mut out = format!("{} finished. Schedule unchanged.\n", cell(&data["task"]));
    if let Some(n) = data["findings"].as_u64() {
        let _ = writeln!(out, "Findings  {n}");
    }
    if let Some(coverage) = data["coverage"].as_str() {
        let _ = writeln!(out, "Reported coverage  {}", single_line(coverage));
    }
    if data["verification_required"] == true {
        let _ = writeln!(
            out,
            "Verify the effects of run {} before continuing.",
            cell(&data["run_id"])
        );
    }
    if let Some(s) = data["summary"].as_str() {
        let _ = writeln!(out, "{}", escape(s, false));
    }
    if !data["log_warning"].is_null() {
        out.push_str("Could not save the run log.\n");
    }
    out
}

fn capabilities(data: &Value) -> String {
    let mut out = format!(
        "Conversation delivery on {} (runtime access not checked)\n",
        cell(&data["platform"])
    );
    for row in data["desktops"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "  {} / {}    local {}    team {}    interaction {}\n    {}",
            cell(&row["desktop"]),
            cell(&row["mode"]),
            cell(&row["local"]),
            cell(&row["team"]),
            cell(&row["interaction"]).replace('_', " "),
            cell(&row["guidance"])
        );
    }
    out.push_str("\nUse --quiet for capabilities and local list or find without --bound or --team. It blocks desktop verification and delivery for this command.\n");
    out.push_str("\nOptional independent-check runners\n");
    for row in data["runners"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "  {}    {}",
            cell(&row["provider"]),
            cell(&row["independent_check"]).replace('_', " ")
        );
    }
    let _ = writeln!(out, "\n{}", cell(&data["handoff"]));
    out
}

fn agent_probe(data: &Value) -> String {
    let (check, limits) = if data["desktop"] == "Zed" {
        ("Zed / Agent Panel    signed CLI check", "")
    } else {
        (
            "Claude Desktop / Chat    address check",
            "Account, project, caller and current turn remain unverified. ",
        )
    };
    format!(
        "{check}: {}    delivery: blocked\n{}\n{limits}No permission was granted.\n",
        cell(&data["observation"]),
        cell(&data["guidance"])
    )
}

fn autopilot(mut data: Value) -> String {
    let fields = data.as_object_mut().unwrap();
    let mut out = String::new();
    for key in [
        "run",
        "state",
        "version",
        "goal",
        "criteria",
        "mode",
        "members",
        "remaining",
        "effects",
    ] {
        if let Some(v) = fields.remove(key) {
            render(&mut out, 0, key, &v);
        }
    }
    // The start payload duplicates the plan and includes a private proof.
    if fields.remove("start").is_some() {
        out.push_str(
            "Review this plan before starting. Use --json to obtain the exact start input.\n",
        );
    }
    render(&mut out, 0, "", &data);
    out
}

fn job_output(op: &str, mut data: Value) -> String {
    match op {
        "job.routes" => {
            let mut out = String::from("Build support only. Account access is unchecked.\n");
            for row in data["routes"].as_array().into_iter().flatten() {
                let _ = writeln!(
                    out,
                    "{}  {}\n  {}",
                    cell(&row["provider"]),
                    cell(&row["capabilities"]["route"]),
                    cell(&row["next_action"])
                );
            }
            out.push_str("Use th job routes --json for execution, history and control limits.\n");
            out
        }
        "job.submit" if let Value::Array(confirm) = data["confirm_command"].take() => {
            let claude = data["provider"] == "claude";
            let mut out = human(data);
            if claude {
                out.push_str("Confirmation authorizes a supervised local Claude Code session and syncs inputs, replies and project metadata to the same Anthropic account. Check the project and turn limit first.\n");
            }
            out.push_str("Review the provider, material and limits before confirming. Each turn can consume model usage. No hard spending cap is available.\n");
            let _ = writeln!(out, "After approval  {}", command_line(&confirm));
            out
        }
        _ => table(op, data),
    }
}

fn handoff_output(data: &Value) -> String {
    format!(
        "Claude Desktop Code    {}    history {}\nOriginal verified {}    Desktop bound {}    Continuation verified {}\n{}\n",
        cell(&data["state"]),
        cell(&data["history"]),
        cell(&data["original_verified"]),
        cell(&data["desktop_bound"]),
        cell(&data["continuation_verified"]),
        cell(&data["next_action"])
    )
}

pub fn list(op: &str, data: Value) -> String {
    if let Some(out) = secret_output(op, &data) {
        return out;
    }
    match op {
        id if id.starts_with("job.") => return job_output(id, data),
        "agent.handoff" => return handoff_output(&data),
        "agent.probe" => return agent_probe(&data),
        "agent.autopilot" => return autopilot(data),
        "agent.capabilities" => return capabilities(&data),
        "login" if data["verified"] == true => return login(&data),
        "status" if data["requests"].is_array() => return team_status(&data),
        "sync" if data["changed"].is_boolean() && data["adopted"].is_string() => {
            let mut out = if data["changed"] == true {
                String::from("Updated to the team version.\n")
            } else if data["mappings"].is_array() {
                String::from("Team revision unchanged.\n")
            } else {
                String::from("No workspace changes.\n")
            };
            secrets_status(&mut out, &data["secrets"]);
            for path in data["updated_paths"].as_array().into_iter().flatten() {
                let _ = writeln!(out, "  {}", cell(path));
            }
            for row in data["schedules"].as_array().into_iter().flatten() {
                let name = cell(&row["task"]);
                if row["status"] == "renewed" {
                    let _ = writeln!(
                        out,
                        "Renewed {name}. Next run {}",
                        cell(&row["next_run_at"])
                    );
                } else if let Some(args) = row["next_command"].as_array() {
                    let reason = match row["status"].as_str() {
                        Some("paused") => format!("{name} paused after the package changed."),
                        Some("blocked") => format!("{name} blocked ({}).", cell(&row["code"])),
                        Some("failed") => {
                            format!("Could not renew {name} ({}).", cell(&row["code"]))
                        }
                        _ => "Could not check local schedules.".into(),
                    };
                    let _ = writeln!(out, "{reason} Run {}", command_line(args));
                }
            }
            for row in data["mappings"].as_array().into_iter().flatten() {
                let _ = writeln!(
                    out,
                    "Mapping {}  {}",
                    cell(&row["target"]),
                    cell(&row["status"])
                );
            }
            if data["latest"] != data["adopted"] {
                out.push_str("A newer team version is available. Run th sync to get it.\n");
            }
            if data["head"] != data["adopted"] {
                out.push_str("Personal commits remain local.\n");
            }
            return out;
        }
        "publish" if data["changed"] == false => return "Nothing to publish.\n".into(),
        "publish" if data["status"] == "confirmed" => {
            return format!(
                "Published successfully. Team commit {}\n",
                cell(&data["commit"])
            );
        }
        "schedule.enable" if data["enabled"] == true && data["dispatch"] != "loaded" => {
            let mut out = format!(
                "Approval saved for {}. Dispatch is {}.\n",
                cell(&data["task"]),
                cell(&data["dispatch"])
            );
            if data["daemon_ready"] != true {
                out.push_str("Check th daemon status. Use th daemon start for this session or th daemon enable to start at login.\n");
            }
            schedule_guidance(&mut out, &data);
            return out;
        }
        "schedule.enable" if data["enabled"] == true => {
            return format!(
                "Enabled {}. Next local run {}\n",
                cell(&data["task"]),
                cell(&data["next_run_at"])
            );
        }
        "schedule.run" if data["outcome"].is_string() => return finished_task(&data),
        "schedule.show" | "schedule.status" if data["task"].is_string() => {
            let mut out = String::new();
            schedule_guidance(&mut out, &data);
            out.push_str(&human(data));
            return out;
        }
        _ => {}
    }
    table(op, data)
}

fn columns(op: &str) -> Option<&'static [(&'static str, &'static str)]> {
    Some(match op {
        "workspace.list" => &[
            ("Workspace", "path"),
            ("Mode", "mode"),
            ("Team", "team"),
            ("State", "storage"),
            ("ID", "local_id"),
        ],
        "skill.list" => &[
            ("Skill", "name"),
            ("Installation", "installation"),
            ("Conflict", "conflict"),
            ("Source", "source"),
        ],
        "repo.list" | "repo.search" => &[
            ("Repository", "name"),
            ("Present", "present"),
            ("Description", "description"),
        ],
        "member.list" => &[
            ("Member", "display_name"),
            ("Role", "role"),
            ("Account", "account_id"),
        ],
        "agent.list" | "agent.find" => &[
            ("Peer", "name"),
            ("Desktop", "desktop"),
            ("Activity", "doing"),
            ("Host", "host_status"),
            ("Responsibility", "charter"),
            ("Project", "project"),
            ("ID", "peer_id"),
        ],
        "agent.inbox" => &[
            ("Request", "request_id"),
            ("Kind", "kind"),
            ("Stage", "stage"),
            ("Next", "next_action"),
        ],
        "job.list" => &[
            ("Job", "job_id"),
            ("Provider", "provider"),
            ("State", "state"),
            ("History", "history"),
            ("Next", "next_action"),
        ],
        "schedule.status" => &[
            ("Task", "task"),
            ("Dispatch", "dispatch"),
            ("Approval", "approval"),
            ("Run", "outcome"),
            ("Next run", "next_run_at"),
        ],
        "schedule.list" => &[
            ("Task", "task"),
            ("Source", "source"),
            ("Dispatch", "dispatch"),
            ("Approval", "approval"),
            ("Next run", "next_run_at"),
        ],
        _ => return None,
    })
}

fn table(op: &str, data: Value) -> String {
    let (Some(columns), Some(items)) = (columns(op), data.get("items")) else {
        return human(data);
    };
    let mut rows = vec![
        columns
            .iter()
            .map(|(title, _)| (*title).to_owned())
            .collect::<Vec<_>>(),
    ];
    for item in items.as_array().into_iter().flatten() {
        rows.push(
            columns
                .iter()
                .map(|(_, key)| match *key {
                    "outcome" if item["active_run"].is_object() => {
                        cell(&item["active_run"]["outcome"])
                    }
                    "outcome" => {
                        let last = &item["last_run"];
                        let mut state = cell(&last["outcome"]);
                        if last["coverage"] == "incomplete" {
                            state.push_str(" (incomplete)");
                        }
                        if last["verification_required"] == true {
                            state.push_str(" (verify)");
                        }
                        state
                    }
                    _ => cell(&item[*key]),
                })
                .collect(),
        );
    }
    let count = rows.len() - 1;
    let mut out = String::new();
    let widths: Vec<_> = (0..columns.len())
        .map(|i| rows.iter().map(|row| row[i].width()).max().unwrap_or(0))
        .collect();
    for row in rows {
        for (i, field) in row.iter().enumerate() {
            if i + 1 == columns.len() {
                out.push_str(field);
            } else {
                out.push_str(field);
                out.push_str(&" ".repeat(widths[i] - field.width() + 2));
            }
        }
        out.push('\n');
    }
    if count == 0 {
        out.push_str("No results\n");
    }
    let _ = writeln!(out, "{count} of {}", data["total_items"]);
    if let Some(cursor) = data["next_cursor"].as_str() {
        let _ = writeln!(out, "Next page  --cursor {}", text(cursor));
    }
    if op.starts_with("schedule.") {
        for row in items.as_array().into_iter().flatten() {
            schedule_guidance(&mut out, row);
        }
    }
    for warning in data["warnings"].as_array().into_iter().flatten() {
        render(&mut out, 0, "warning", warning);
    }
    out
}

pub fn publication(details: &Value) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Team  {}    Account  {}",
        cell(&details["team"]),
        cell(&details["account_id"]),
    );
    if let Some(author) = details["author"].as_object() {
        let _ = writeln!(
            out,
            "Author  {} <{}>",
            cell(&author["name"]),
            cell(&author["email"])
        );
    }
    let _ = writeln!(
        out,
        "Message  {}\nSelected  {} file(s)",
        cell(&details["message"]),
        details["files"]
    );
    if details["exceeds_size_limit"] == true {
        let _ = writeln!(
            out,
            "Encoded  {} bytes (4 MiB limit)",
            details["encoded_bytes"]
        );
    }
    for file in details["selection"].as_array().into_iter().flatten() {
        let mode = if file["delete"] == true {
            "delete".into()
        } else {
            cell(&file["version"]["mode"])
        };
        let _ = writeln!(
            out,
            "  {mode}  {}  {}",
            cell(&file["source"]),
            cell(&file["path"])
        );
    }
    let _ = writeln!(out, "Remaining local  {}", details["remaining_files"]);
    for name in details["remaining"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "  {}", cell(name));
    }
    skills::impact(&mut out, details);
    for warning in details["warnings"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "Warning  {}", cell(warning));
    }
    out.push_str(&text(details["patch"].as_str().unwrap_or_default()));
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn job_review_shows_the_plan_before_the_quoted_confirmation() {
        let out = list(
            "job.submit",
            json!({
                "plan":{"input":{"material":"Review only\n\u{1b}inspect"}},
                "confirm_command":["th","--workspace","/private folder","job","submit","--confirm","token"]
            }),
        );
        assert!(out.contains("Review only") && !out.contains('\u{1b}'));
        assert!(out.contains("No hard spending cap"));
        assert!(!out.contains("Anthropic"));
        assert!(out.ends_with("th --workspace '/private folder' job submit --confirm token\n"));
    }
    #[test]
    fn remote_control_review_discloses_sync_before_confirmation() {
        let out = list(
            "job.submit",
            json!({"provider":"claude","confirm_command":["th","job","submit","--confirm","token"]}),
        );
        let (review, _) = out.split_once("th job submit --confirm token").unwrap();
        assert!(review.contains("Anthropic") && review.contains("project metadata"));
        assert!(review.contains("No hard spending cap"));
    }
    #[test]
    fn autopilot_displays_scope_and_progress_without_the_start_proof() {
        let view = list(
            "agent.autopilot",
            json!({
                "run":"original","state":"planned","goal":"Review","members":[{"role":"lead"}],
                "remaining":2,"effects":"none","events":[],"start":{"proof":"private-proof"}
            }),
        );
        assert!(view.starts_with("run  original\nstate  planned\n"));
        assert!(view.contains("role  lead") && view.contains("remaining  2"));
        assert!(view.contains("--json") && !view.contains("private-proof"));
    }
    #[test]
    fn terminal_width() {
        let output = list(
            "member.list",
            json!({"items":[{"display_name":"陈云","role":"editor","account_id":"a"}],"total_items":1}),
        );
        assert_eq!(
            output,
            "Member  Role    Account\n陈云    editor  a\n1 of 1\n"
        );
    }
    #[test]
    fn status_guidance_follows_verified_receipts() {
        let mut status = json!({
            "workspace":"/local/a team", "base":"old", "latest":"old", "notices":[],
            "requests":[{"status":"pending","reason":"base_current","base":"old","preview_id":"p_x"}]
        });
        assert!(
            team_status(&status).contains("th --workspace '/local/a team' publish --confirm p_x")
        );
        status["remote_error"] = json!("TEAM_UNAVAILABLE");
        let offline = team_status(&status);
        assert!(offline.starts_with("Publication unconfirmed.") && offline.contains("Reconnect"));
        assert!(!offline.contains("--confirm"));
        status["remote_error"] = Value::Null;
        status["requests"] = json!([]);
        status["latest"] = json!("new");
        status["notices"] = json!([{"code":"TEAM_VERSION_CHANGED","paths":["README.md"]}]);
        let conflict = team_status(&status);
        assert!(conflict.contains("README.md"));
        assert_eq!(conflict.matches(" sync").count(), 1);
    }
    #[test]
    fn desktop_probes_never_announce_delivery_or_permission() {
        for (desktop, mode, observation) in [
            ("Claude Desktop", "Chat", "matched"),
            ("Zed", "Agent Panel", "signed_cli"),
        ] {
            let view = list(
                "agent.probe",
                json!({"desktop":desktop, "observation":observation, "guidance":"Check scope"}),
            );
            assert!(view.starts_with(&format!("{desktop} / {mode}")));
            assert!(view.contains(&format!(
                "{observation}    delivery: blocked\nCheck scope\n"
            )));
            assert_eq!(
                view.contains("remain unverified"),
                desktop == "Claude Desktop"
            );
            assert!(view.ends_with("No permission was granted.\n"));
        }
    }

    #[test]
    fn list_views() {
        for (op, title, key) in [
            ("workspace.list", "Workspace", "path"),
            ("skill.list", "Skill", "name"),
            ("repo.list", "Repository", "name"),
            ("member.list", "Member", "display_name"),
            ("job.list", "Job", "job_id"),
            ("schedule.list", "Task", "task"),
        ] {
            let view = list(
                op,
                json!({"items":[{(key):"row\n\u{1b}"}],"total_items":2,"next_cursor":"token"}),
            );
            assert!(view.starts_with(title));
            assert!(view.contains("row\\n\\u{1b}"));
            assert!(view.ends_with("1 of 2\nNext page  --cursor token\n"));
            assert!(list(op, json!({"items":[],"total_items":0})).contains("No results"));
        }
    }
}
