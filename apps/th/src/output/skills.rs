//! Present static evidence separately from the member's actual execution results.
use super::{Value, Write, cell};

fn evidence(out: &mut String, r: &Value, all: bool) {
    if r["status"] == "blocked" {
        out.push_str("  Static checks blocked. Review the issues below.\n");
    } else {
        out.push_str("  Runtime unverified. Only static evidence is available.\n");
    }
    for issue in r["issues"].as_array().into_iter().flatten() {
        let note = match issue.as_str() {
            Some("source_conflict") => "Resolve the source conflict before choosing a package.",
            Some("limit_reached") => {
                "Partial inspection. Review the remaining declarations and references."
            }
            Some("invalid_tool") => "Review metadata.th-tools. Use command names only.",
            _ => "Review the Skill metadata. Use plain text for declarations.",
        };
        let _ = writeln!(out, "  {note}");
    }
    let check = &r["check"];
    if check["path"].is_string() {
        let _ = writeln!(
            out,
            "  Check  {}  {} (not run)",
            cell(&check["path"]),
            cell(&check["status"])
        );
    } else if all {
        out.push_str("  Check  no conventional entry found (not run)\n");
    }
    for t in r["tools"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "  Tool  {}  {}", cell(&t["status"]), cell(&t["name"]));
    }
    for f in r["references"].as_array().into_iter().flatten() {
        let label = match f["scope"].as_str() {
            Some("package") if !all && f["status"] == "present" => continue,
            Some("package") => "Package file",
            Some("workspace") => "Workspace file (outside package approval)",
            _ => {
                out.push_str("  External or private reference  unverified (not inspected)\n");
                continue;
            }
        };
        let _ = writeln!(
            out,
            "  {label}  {}  {}",
            cell(&f["status"]),
            cell(&f["path"])
        );
    }
}

pub(super) fn doctor(out: &mut String, rows: &[Value], focused: bool) {
    for row in rows {
        let r = &row["readiness"];
        if !focused && r["status"] != "blocked" && r["issues"].as_array().is_none_or(Vec::is_empty)
        {
            continue;
        }
        let _ = writeln!(
            out,
            "Skill  {}  [{}]  {}",
            cell(&row["name"]),
            cell(&row["installation"]),
            cell(&row["source"])
        );
        if focused {
            let _ = writeln!(out, "  Guide  {}", cell(&row["guide"]));
        }
        evidence(out, r, focused);
    }
    if focused && !rows.is_empty() {
        out.push_str("Review the guide and dependencies before use. No Skill code was run.\n");
    } else if !rows.is_empty() {
        out.push_str("Inspect a source and its dependencies with th doctor --skill NAME. No Skill code was run.\n");
    }
}

fn lines(out: &mut String, label: &str, paths: &Value) {
    for p in paths.as_array().into_iter().flatten() {
        let _ = writeln!(out, "  {label}  {}", cell(p));
    }
}

pub(super) fn impact(out: &mut String, details: &Value) {
    let Some(rows) = details["skill_impact"].as_array().filter(|r| !r.is_empty()) else {
        return;
    };
    out.push_str("Skill impact on adoption (proposed team files)\n");
    for row in rows {
        let _ = writeln!(out, "{}  {}", cell(&row["name"]), cell(&row["change"]));
        let unpublished = row["unpublished"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<std::collections::BTreeSet<_>>();
        for p in row["retained"].as_array().into_iter().flatten() {
            let effect = if p.as_str().is_some_and(|path| unpublished.contains(path)) {
                "missing from team"
            } else {
                "keeps team version"
            };
            let _ = writeln!(out, "  Omitted ({effect})  {}", cell(p));
        }
        lines(out, "Deleted", &row["deleted"]);
        lines(out, "Executable", &row["executable"]);
        if row["readiness"].is_object() {
            evidence(out, &row["readiness"], false);
        }
        let schedules = &row["schedules"];
        if schedules["invalid"] == true || schedules["previous_invalid"] == true {
            out.push_str("  Schedule impact uncertain. Check the previous and proposed recipes.\n");
        }
        lines(out, "Missing task entry", &schedules["missing_entries"]);
        lines(
            out,
            "Task entry needs execute permission",
            &schedules["not_executable"],
        );
        lines(
            out,
            "If enabled, review approval after adoption",
            &schedules["review"],
        );
        lines(out, "New task (requires opt-in)", &schedules["added"]);
        lines(out, "Task removed", &schedules["removed"]);
    }
    out.push_str(
        "Review missing or omitted files before sharing. No files were added to your selection.\n",
    );
}
