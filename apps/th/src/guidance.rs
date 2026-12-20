//! Report observed user entry points without evaluating agent configuration.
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

pub fn entries(home: &Path) -> Vec<Value> {
    let config = location("XDG_CONFIG_HOME", home.join(".config"));
    let mut paths = BTreeSet::from([home.join(".agents/skills")]);
    for (base, files) in [
        (
            location("CODEX_HOME", home.join(".codex")),
            &["AGENTS.md", "AGENTS.override.md", "config.toml", "skills"][..],
        ),
        (
            location("CLAUDE_CONFIG_DIR", home.join(".claude")),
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
            let status = match path.symlink_metadata() {
                Ok(m) if m.is_symlink() => "link",
                Ok(m) if m.is_file() => "file",
                Ok(m) if m.is_dir() => "directory",
                Ok(_) => "other",
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if path != home.join(".agents/skills") {
                        return None;
                    }
                    "absent"
                }
                Err(_) => "unreadable",
            };
            Some(json!({"path":path,"status":status}))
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
    let version = file
        .metadata()
        .ok()
        .filter(|m| m.is_file() && m.len() <= 1024 * 1024)
        .and_then(|_| fs::read_to_string(file).ok())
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
