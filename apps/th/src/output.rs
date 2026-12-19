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
        fields.insert("discovered_skills".into(), Value::from(rows.len()));
    }
    let mut out = String::new();
    render(&mut out, 0, "", &value);
    out
}
