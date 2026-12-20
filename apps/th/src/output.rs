//! Present the same facts on a terminal without making people read the JSON envelope.
use serde_json::Value;
use std::fmt::Write;
use unicode_width::UnicodeWidthStr;

fn text(value: &str) -> String {
    escape(value, true)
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
pub fn human(mut value: Value) -> String {
    if let Some(fields) = value.as_object_mut()
        && fields.get("skills").is_some_and(Value::is_array)
        && let Some(Value::Array(rows)) = fields.remove("skills")
    {
        let conflicts: Vec<_> = rows.iter().filter(|r|r["conflict"]==true)
            .map(|r|serde_json::json!({"name":r["name"], "source":r["source"], "installation":r["installation"]})).collect();
        if !conflicts.is_empty() {
            fields.insert("skill_conflicts".into(), Value::Array(conflicts));
        }
    }
    let mut out = String::new();
    match value["mode"].as_str() {
        Some("dry_run") => out.push_str("Dry run, nothing saved\n"),
        Some("review") => out.push_str("Review saved\n"),
        _ => (),
    }
    if let Some(args) = value.get_mut("confirm_command")
        && let Some(command) = args.as_array()
    {
        *args = Value::String(
            command
                .iter()
                .filter_map(Value::as_str)
                .map(|a| {
                    if a.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
                    {
                        a.to_owned()
                    } else {
                        format!("'{}'", a.replace(char::from(39), "'\\''"))
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    if value["mode"] == "review" && value["patch"].is_string() {
        out.push_str(&publication(&value));
        render(&mut out, 0, "confirm_command", &value["confirm_command"]);
    } else {
        render(&mut out, 0, "", &value);
    }
    out
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::String(v) => escape(v, false),
        v => v.to_string(),
    }
}

pub fn list(op: &str, data: Value) -> String {
    let columns: &[(&str, &str)] = match op {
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
        "repo.list" => &[
            ("Repository", "name"),
            ("Present", "present"),
            ("Description", "description"),
        ],
        "member.list" => &[
            ("Member", "display_name"),
            ("Role", "role"),
            ("Account", "account_id"),
        ],
        "schedule.list" => &[
            ("Task", "task"),
            ("Source", "source"),
            ("Timer", "timer_state"),
            ("Approval", "approval"),
            ("Next run", "next_run_at"),
        ],
        _ => return human(data),
    };
    let Some(items) = data.get("items") else {
        return human(data);
    };
    let mut rows = vec![
        columns
            .iter()
            .map(|(title, _)| (*title).to_owned())
            .collect::<Vec<_>>(),
    ];
    for item in items.as_array().into_iter().flatten() {
        rows.push(columns.iter().map(|(_, key)| cell(&item[*key])).collect());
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
    for warning in data["warnings"].as_array().into_iter().flatten() {
        render(&mut out, 0, "warning", warning);
    }
    if data["user_migration_pending"] == true {
        out.push_str("User migration pending\n");
    }
    out
}

pub fn publication(details: &Value) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Team  {}    Workspace  {}    Account  {}",
        cell(&details["team"]),
        cell(&details["workspace_id"]),
        cell(&details["account_id"])
    );
    let _ = writeln!(
        out,
        "Message  {}\nReview  {}\nEncoded  {} / 4194304 bytes (4 MiB)",
        cell(&details["message"]),
        cell(&details["review_id"]),
        details["encoded_bytes"]
    );
    let _ = writeln!(
        out,
        "Selected  {} files, {} raw bytes",
        details["files"], details["raw_bytes"]
    );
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
    fn list_views() {
        for (op, title, key) in [
            ("workspace.list", "Workspace", "path"),
            ("skill.list", "Skill", "name"),
            ("repo.list", "Repository", "name"),
            ("member.list", "Member", "display_name"),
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
