//! Report observed entry points without evaluating agent configuration.
use crate::{Result, update, workspace};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};

fn location(var: &str, default: PathBuf) -> PathBuf {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or(default)
}

pub const CLAUDE_SKILLS: &str = ".claude/skills";

pub fn claude_config(home: &Path) -> PathBuf {
    location("CLAUDE_CONFIG_DIR", home.join(".claude"))
}

fn status(path: &Path) -> &'static str {
    match path.symlink_metadata() {
        Ok(m) if m.is_symlink() => "link",
        Ok(m) if m.is_file() => "file",
        Ok(m) if m.is_dir() => "directory",
        Ok(_) => "other",
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "absent",
        Err(_) => "unreadable",
    }
}

// List the shared entry even when an individual host selects an override.
// Metadata alone says nothing about a desktop's loading order or permissions.
pub fn project_entries(dir: &Path, origin: &str) -> Vec<Value> {
    // A linked configuration directory is itself an observed entry. Do not
    // follow it to enumerate files belonging to a different project or user.
    let nested: &[&str] = match status(&dir.join(".claude")) {
        "directory" => &[".claude/CLAUDE.md", CLAUDE_SKILLS],
        "absent" => &[],
        _ => &[".claude"],
    };
    [
        "AGENTS.md",
        "AGENTS.override.md",
        "CLAUDE.md",
        "GEMINI.md",
        "README.md",
        "docs",
        "repositories.yaml",
    ]
    .into_iter()
    .chain(nested.iter().copied())
    .filter_map(|name| {
        let path = dir.join(name);
        let status = status(&path);
        (status != "absent").then(|| json!({"path":path,"status":status,"origin":origin}))
    })
    .collect()
}

pub fn entries(home: &Path) -> Vec<Value> {
    let config = location("XDG_CONFIG_HOME", home.join(".config"));
    let mut paths = BTreeSet::from([home.join(".agents/skills")]);
    for (base, files) in [
        (
            location("CODEX_HOME", home.join(".codex")),
            &["AGENTS.md", "AGENTS.override.md", "config.toml", "skills"][..],
        ),
        (
            claude_config(home),
            &["CLAUDE.md", "settings.json", "skills"],
        ),
        (
            location("GEMINI_CLI_HOME", home.to_owned()).join(".gemini"),
            &["GEMINI.md", "settings.json", "skills"],
        ),
        (
            config.join("opencode"),
            &["AGENTS.md", "opencode.json", "skills"],
        ),
        (
            home.join(".cursor"),
            &["rules", "skills", "cli-config.json"],
        ),
        (
            home.join(".copilot"),
            &["copilot-instructions.md", "skills"],
        ),
    ] {
        for file in files {
            paths.insert(base.join(file));
        }
    }
    paths
        .into_iter()
        .filter_map(|path| {
            let status = status(&path);
            (status != "absent" || path == home.join(".agents/skills"))
                .then(|| json!({"path":path,"status":status}))
        })
        .collect()
}

pub fn inspect(active: &str) -> Result<Value> {
    let home = workspace::home()?;
    let path = home.join(".agents/skills/th");
    let ownership = if fs::read_link(&path).is_ok_and(|p| p == home.join(".th/current/skills/th")) {
        "managed"
    } else if path.exists() || path.is_symlink() {
        "independent"
    } else {
        "absent"
    };
    let file = path.join("SKILL.md");
    let version = crate::resources::read_skill(&file)
        .and_then(|s| th_resources::frontmatter(&s))
        .filter(|v| v["name"].as_str() == Some("th"))
        .and_then(|v| v["metadata"]["cli-version"].as_str().map(str::to_owned))
        .filter(|s| update::parts(s).is_some());
    let status = match version.as_deref() {
        Some(v) if v == active => "match",
        Some(_) => "drift",
        None => "unknown",
    };
    let mut report =
        json!({"path":path,"ownership":ownership,"declared_version":version,"status":status});
    if ownership == "independent" && status == "drift" {
        report["warning"] = json!({"code":"SKILL_VERSION_DRIFT","action":"Refresh the independent th Skill with its original installer and start a new agent session."});
    }
    Ok(report)
}
