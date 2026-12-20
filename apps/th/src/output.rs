//! Present the same facts on a terminal without making people read the JSON envelope.
use serde_json::Value;
use std::fmt::Write;

fn text(value: &str) -> String {
    let mut safe = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_control() && !matches!(ch, '\n' | '\t') {
            safe.extend(ch.escape_default());
        } else {
            safe.push(ch);
        }
    }
    safe
}
fn render(out: &mut String, depth: usize, key: &str, value: &Value) {
    let prefix = "  ".repeat(depth);
    let label = key.replace('_', " ");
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
    render(&mut out, 0, "", &value);
    out
}
