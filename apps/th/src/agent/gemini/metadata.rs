//! Bind only a tool call in a top-level Gemini Desktop conversation. The
//! desktop verifier separately checks the live account and the two processes.
use super::denied;
use crate::{Result, runtime};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    env,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
use th_mailbox::valid_id;

pub(super) struct Identity {
    pub thread: String,
    pub project_id: String,
    pub cwd: PathBuf,
    pub pid: u32,
    pub helper_pid: u32,
    pub trajectory: [u8; 32],
}

const CLI: &str = "Gemini.app/Contents/Helpers/agy";

fn run(cmd: &mut Command, until: Instant, limit: u64) -> Result<Output> {
    let seconds = until.saturating_duration_since(Instant::now()).as_secs();
    if seconds == 0 {
        return Err(denied());
    }
    let out =
        runtime::output(cmd.stdin(Stdio::null()), seconds, limit + 1).map_err(|_| denied())?;
    if !out.status.success() || out.stdout.len() as u64 > limit {
        return Err(denied());
    }
    Ok(out)
}

fn parent(pid: u32, until: Instant) -> Result<(u32, PathBuf)> {
    let out = run(
        Command::new("/bin/ps").env_clear().args([
            "-ww",
            "-p",
            &pid.to_string(),
            "-o",
            "ppid=,comm=",
        ]),
        until,
        4096,
    )?;
    let row = std::str::from_utf8(&out.stdout)
        .map_err(|_| denied())?
        .trim();
    let (ancestor, exe) = row.split_once(char::is_whitespace).ok_or_else(denied)?;
    Ok((
        ancestor.parse().map_err(|_| denied())?,
        PathBuf::from(exe.trim_start()),
    ))
}

// Negative signal only. Clearing the Gemini environment and claiming a
// Codex thread must not silently select the other desktop's caller path.
fn in_gemini_tree(mut pid: u32, mut process: impl FnMut(u32) -> Result<(u32, PathBuf)>) -> bool {
    for _ in 0..6 {
        if pid <= 1 {
            break;
        }
        let Ok((next, exe)) = process(pid) else {
            break;
        };
        if exe.ends_with(CLI) || exe.ends_with("Gemini.app/Contents/MacOS/Gemini") {
            return true;
        }
        pid = next;
    }
    false
}

pub(super) fn gemini_ancestor() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let until = Instant::now() + Duration::from_secs(2);
    rustix::process::getppid()
        .is_some_and(|id| in_gemini_tree(id.as_raw_pid().cast_unsigned(), |p| parent(p, until)))
}

fn ancestry(
    mut pid: u32,
    cli: &Path,
    mut process: impl FnMut(u32) -> Result<(u32, PathBuf)>,
) -> Result<(u32, u32)> {
    if !cli.is_absolute() || !cli.ends_with(CLI) {
        return Err(denied());
    }
    let app = cli
        .ancestors()
        .nth(2)
        .ok_or_else(denied)?
        .join("MacOS/Gemini");
    for _ in 0..6 {
        if pid <= 1 {
            return Err(denied());
        }
        let (next, exe) = process(pid)?;
        if exe == cli {
            if next > 1 && process(next)?.1 == app {
                return Ok((next, pid));
            }
            return Err(denied());
        }
        if !matches!(exe.to_str(), Some("/bin/zsh" | "/bin/bash" | "/bin/sh")) {
            return Err(denied());
        }
        pid = next;
    }
    Err(denied())
}

fn check_signatures(cli: &Path, pid: u32, until: Instant) -> Result<()> {
    const REQUIREMENT: &str = r#"-R=anchor apple generic and certificate leaf[subject.OU] = "EQHXZ8M8AV" and identifier "cli""#;
    let mut verify = Command::new("/usr/bin/codesign");
    verify.env_clear().args(["--verify", "--strict"]);
    run(verify.arg(REQUIREMENT).arg(cli), until, 4096)?;
    // Validate live code separately from reading its identity. PID validation
    // without verbose flags checks the running process, not every nested bundle.
    let target = pid.to_string();
    run(
        Command::new("/usr/bin/codesign")
            .env_clear()
            .args(["--verify", "--strict", &target]),
        until,
        4096,
    )?;
    let meta = run(
        Command::new("/usr/bin/codesign")
            .env_clear()
            .args(["-dv", &target]),
        until,
        4096,
    )?;
    let text = std::str::from_utf8(&meta.stderr).map_err(|_| denied())?;
    for required in [
        "Identifier=com.google.GeminiMacOS",
        "TeamIdentifier=EQHXZ8M8AV",
    ] {
        if !text.lines().any(|line| line == required) {
            return Err(denied());
        }
    }
    Ok(())
}

// Deserialize only the public binding fields. Tool arguments and all other
// source data are ignored and never included in the identity or diagnostics.
#[derive(Deserialize)]
struct Source {
    tool: Tool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tool {
    conversation_id: String,
    tool_call: Call,
}
#[derive(Deserialize)]
struct Call {
    id: String,
}
fn check_source(thread: &str, project: &str, source: &str) -> Result<()> {
    if !valid_id(thread) || !valid_id(project) || source.len() > 256 * 1024 {
        return Err(denied());
    }
    let Source { tool } = serde_json::from_str(source).map_err(|_| denied())?;
    let call = tool.tool_call.id;
    if tool.conversation_id != thread || call.trim().is_empty() || call.contains(char::is_control) {
        return Err(denied());
    }
    Ok(())
}

#[derive(Deserialize)]
struct Envelope {
    response: Response,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    conversation_metadata: Conversation,
}
#[derive(Deserialize)]
struct Conversation {
    metadata: Metadata,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    root_conversation_id: String,
    project_id: String,
    parent_conversation_id: String,
    nesting_depth: u32,
    #[serde(rename = "subagentSpec")]
    _root: (),
    workspace_uris: [String; 1],
    workspaces: [Folder; 1],
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Folder {
    workspace_folder_absolute_uri: String,
}
fn workspace(bytes: &[u8], thread: &str, project: &str, cwd: &Path) -> Result<PathBuf> {
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| denied())?;
    let m = envelope.response.conversation_metadata.metadata;
    let [uri] = m.workspace_uris;
    let [folder] = m.workspaces;
    if m.root_conversation_id != thread
        || m.project_id != project
        || !m.parent_conversation_id.is_empty()
        || m.nesting_depth != 0
        || uri != folder.workspace_folder_absolute_uri
        || !uri.starts_with("file:///")
    {
        return Err(denied());
    }
    let url = url::Url::parse(&uri).map_err(|_| denied())?;
    if url.query().is_some() || url.fragment().is_some() || url.as_str() != uri {
        return Err(denied());
    }
    let root = url
        .to_file_path()
        .map_err(|()| denied())?
        .canonicalize()
        .map_err(|_| denied())?;
    if root.parent().is_none() || !root.is_dir() || !cwd.starts_with(&root) {
        return Err(denied());
    }
    Ok(root)
}

fn at(step: &'static str) -> crate::Error {
    denied().data(serde_json::json!({"step":step}))
}

// Desktop metadata can be looked up by a different conversation in the
// same project. Pin the separate native tool trajectory across turns.
// This is local correlation evidence, never a bearer credential.
fn trajectory(thread: &str, project: &str, run: &str) -> Result<[u8; 32]> {
    if !valid_id(run) || run == thread || run == project {
        return Err(at("trajectory"));
    }
    Ok(Sha256::new()
        .chain_update(b"th/gemini/trajectory/1:")
        .chain_update(run.as_bytes())
        .finalize()
        .into())
}

pub(super) fn verify() -> Result<Identity> {
    if !cfg!(target_os = "macos") {
        return Err(at("platform"));
    }
    let until = Instant::now() + Duration::from_secs(10);
    let var = |name| env::var(name).map_err(|_| at("environment"));
    let thread = var("ANTIGRAVITY_CONVERSATION_ID")?;
    let project_id = var("ANTIGRAVITY_PROJECT_ID")?;
    check_source(&thread, &project_id, &var("ANTIGRAVITY_SOURCE_METADATA")?)
        .map_err(|_| at("tool_source"))?;
    let trajectory = trajectory(&thread, &project_id, &var("ANTIGRAVITY_TRAJECTORY_ID")?)?;
    let cli = PathBuf::from(var("ANTIGRAVITY_AGENTAPI_EXE")?);
    if !cli.is_absolute() || cli.canonicalize().map_err(|_| at("helper_path"))? != cli {
        return Err(at("helper_path"));
    }
    let lineage = || {
        let id = rustix::process::getppid().ok_or_else(|| at("lineage"))?;
        ancestry(id.as_raw_pid().cast_unsigned(), &cli, |p| parent(p, until))
            .map_err(|_| at("lineage"))
    };
    let (pid, helper_pid) = lineage()?;
    check_signatures(&cli, pid, until).map_err(|_| at("signature"))?;
    let result = run(
        Command::new(&cli).args(["agentapi", "get-conversation-metadata", &thread]),
        until,
        256 * 1024,
    )
    .map_err(|_| at("metadata"))?;
    let current = env::current_dir()
        .and_then(|p| p.canonicalize())
        .map_err(|_| at("cwd"))?;
    let cwd =
        workspace(&result.stdout, &thread, &project_id, &current).map_err(|_| at("workspace"))?;
    if lineage()? != (pid, helper_pid) {
        return Err(at("lineage_changed"));
    }
    Ok(Identity {
        thread,
        project_id,
        cwd,
        pid,
        helper_pid,
        trajectory,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const THREAD: &str = "1334f853-1891-4c8c-b24c-03cf470aab12";
    const PROJECT: &str = "bcd5fffe-873b-4d18-b13a-32afc26902a9";

    #[test]
    fn only_the_registered_helper_and_its_desktop_can_be_ancestors() {
        let cli = Path::new("/Applications/Gemini.app/Contents/Helpers/agy");
        let gemini = PathBuf::from("/Applications/Gemini.app/Contents/MacOS/Gemini");
        let tree = |id| match id {
            6 => Ok((5, PathBuf::from("/bin/zsh"))),
            5 => Ok((4, cli.to_owned())),
            4 => Ok((1, gemini.clone())),
            _ => Err(denied()),
        };
        assert_eq!(ancestry(6, cli, tree).unwrap(), (4, 5));
        assert_eq!(ancestry(5, cli, tree).unwrap(), (4, 5));
        for path in ["agy", "/tmp/agy", "/tmp/Gemini.app/Contents/Helpers/agy"] {
            assert!(ancestry(6, Path::new(path), tree).is_err());
        }
        // A standalone CLI, an arbitrary ancestor or a different copy of the app.
        for parent_path in ["/bin/bash", "/tmp/Gemini.app/Contents/MacOS/Gemini"] {
            assert!(
                ancestry(6, cli, |p| if p == 4 {
                    Ok((1, parent_path.into()))
                } else {
                    tree(p)
                })
                .is_err()
            );
        }
        assert!(
            ancestry(6, cli, |p| if p == 6 {
                Ok((5, "/tmp/zsh".into()))
            } else {
                tree(p)
            })
            .is_err()
        );
        assert!(ancestry(7, cli, |_| Ok((7, "/bin/sh".into()))).is_err());
    }

    #[test]
    fn a_stripped_environment_cannot_disguise_the_gemini_parent_as_codex() {
        let tree = |pid| match pid {
            5 => Ok((4, "/tmp/other-wrapper".into())),
            4 => Ok((3, "/Applications/Gemini.app/Contents/Helpers/agy".into())),
            3 => Ok((1, "/Applications/Gemini.app/Contents/MacOS/Gemini".into())),
            2 => Ok((1, "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT".into())),
            _ => Err(denied()),
        };
        assert!(in_gemini_tree(5, tree));
        assert!(in_gemini_tree(3, tree));
        assert!(!in_gemini_tree(2, tree));
    }

    #[test]
    fn ids_must_match_the_tool_source_without_relying_on_its_arguments() {
        let source = json!({"tool": {
            "conversationId": THREAD,
            "toolCall": {"id":"synthetic-call","argumentsJson":"not a JSON document"}
        }});
        assert!(check_source(THREAD, PROJECT, &source.to_string()).is_ok());
        assert!(check_source(PROJECT, THREAD, &source.to_string()).is_err());
        assert!(check_source(THREAD, "not-a-project-id", &source.to_string()).is_err());
        for id in [json!(" "), json!("\n"), Value::Null, json!(1)] {
            let mut missing = source.clone();
            missing["tool"]["toolCall"]["id"] = id;
            assert!(check_source(THREAD, PROJECT, &missing.to_string()).is_err());
        }
    }

    #[test]
    fn tool_trajectory_is_separate_from_the_address() {
        for id in ["", THREAD, PROJECT, "not-a-session"] {
            assert!(trajectory(THREAD, PROJECT, id).is_err());
        }
        let a = "bc4d840a-22f5-4e7b-853e-9c76257f98b2";
        let b = "1491029b-b098-4213-9078-335f12006768";
        let mark = trajectory(THREAD, PROJECT, a).unwrap();
        assert_eq!(trajectory(THREAD, PROJECT, a).unwrap(), mark);
        assert_ne!(trajectory(THREAD, PROJECT, b).unwrap(), mark);
    }

    fn metadata(uri: &str) -> Value {
        json!({"response":{"conversationMetadata":{"metadata":{
            "rootConversationId":THREAD, "parentConversationId":"",
            "projectId":PROJECT, "nestingDepth":0, "subagentSpec":null,
            "workspaceUris":[uri], "workspaces":[{"workspaceFolderAbsoluteUri":uri}]
        }}}})
    }
    fn root(value: &Value, at: &Path) -> Result<PathBuf> {
        workspace(&serde_json::to_vec(value).unwrap(), THREAD, PROJECT, at)
    }

    #[test]
    fn a_single_root_conversation_in_the_current_workspace_is_required() {
        let cwd = env::current_dir().unwrap().canonicalize().unwrap();
        let uri = url::Url::from_directory_path(&cwd).unwrap();
        let ok = metadata(uri.as_str());
        assert_eq!(root(&ok, &cwd).unwrap(), cwd);
        assert_eq!(root(&ok, &cwd.join("src")).unwrap(), cwd);
        assert!(root(&ok, cwd.parent().unwrap()).is_err());
        assert!(root(&ok, &cwd.with_extension("other")).is_err());
        for (field, value) in [
            ("rootConversationId", json!(PROJECT)),
            ("projectId", json!(THREAD)),
            ("parentConversationId", json!(THREAD)),
            ("nestingDepth", json!(1)),
            ("subagentSpec", json!({})),
            ("workspaceUris", json!([uri.as_str(), uri.as_str()])),
            ("workspaces", json!([])),
            (
                "workspaces",
                json!([{"workspaceFolderAbsoluteUri":"file:///"}]),
            ),
        ] {
            let mut changed = ok.clone();
            changed["response"]["conversationMetadata"]["metadata"][field] = value;
            assert!(root(&changed, &cwd).is_err(), "{field}");
        }
        for invalid in [
            "file:///",
            "file://remote/share",
            "file:relative",
            "file:///tmp/../",
            "https://example.invalid/",
        ] {
            assert!(root(&metadata(invalid), &cwd).is_err());
        }
    }
}
