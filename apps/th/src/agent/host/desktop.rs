//! A thread started by a private server may persist and still be absent from
//! Desktop. Accept the invitation in the new Desktop conversation itself.
//! Never create an orphan, inject history or wake a thread to make it visible.
use super::{
    Result, Server, Value, approval, busy, inspect, mismatch, ongoing, open_with, protocol,
};
use crate::{
    Error,
    agent::ancestry::{Source, parent, run, source},
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

fn attended() -> Error {
    Error::new(
        3,
        "AGENT_DESKTOP_REQUIRED",
        "Check the intended root conversation in ChatGPT Desktop (Codex) and its project. For a new invitation, run the registration command from that new conversation's native tool. Continue there with the same invitation if already opened.",
    )
}

// The CLI is independently available outside Desktop. Check the live chain,
// not just a signed executable on PATH or a client-supplied originator.
fn desktop_cli(
    mut pid: u32,
    mut lookup: impl FnMut(u32) -> Result<(u32, PathBuf)>,
    mut signed: impl FnMut(u32, &str) -> Result<()>,
) -> Result<PathBuf> {
    for _ in 0..6 {
        if pid <= 1 {
            break;
        }
        let (helper, cli) = lookup(pid)?;
        if matches!(cli.to_str(), Some("/bin/zsh" | "/bin/sh" | "/bin/bash")) {
            pid = helper;
            continue;
        }
        if !cli.is_absolute()
            || !cli.ends_with("Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex")
            || helper <= 1
        {
            break;
        }
        let contents = cli.ancestors().nth(6).ok_or_else(attended)?;
        let (app, broker) = lookup(helper)?;
        if app <= 1 || !broker.starts_with(contents.join("Frameworks")) {
            break;
        }
        let (_, executable) = lookup(app)?;
        if executable != contents.join("MacOS/ChatGPT")
            && executable != contents.join("MacOS/Codex")
        {
            break;
        }
        signed(pid, "codex")?;
        signed(helper, "com.openai.codex.helper")?;
        signed(app, "com.openai.codex")?;
        return Ok(cli);
    }
    Err(attended())
}

fn native_command() -> Result<Command> {
    let until = Instant::now() + Duration::from_secs(4);
    let pid = rustix::process::getppid()
        .ok_or_else(attended)?
        .as_raw_pid()
        .cast_unsigned();
    let signed = |p: u32, identifier: &str| {
        let requirement = format!(
            r#"-R=anchor apple generic and identifier "{identifier}" and certificate leaf[subject.OU] = "2DC432GLL2""#
        );
        run(
            Command::new("/usr/bin/codesign").env_clear().args([
                "--verify",
                "--strict",
                &requirement,
                &p.to_string(),
            ]),
            until,
            4096,
        )?;
        Ok(())
    };
    let cli = desktop_cli(pid, |p| parent(p, until), signed).map_err(|_| attended())?;
    let mut command = Command::new(cli);
    command.current_dir(crate::workspace::home()?);
    Ok(command)
}

fn desktop_metadata(info: &Value, issued: u64) -> Result<()> {
    if info["ephemeral"] != false
        || info["createdAt"].as_u64().is_none_or(|time| time < issued)
        || !matches!(info["source"].as_str(), Some("vscode" | "appServer"))
        || info["originator"] != "Codex Desktop"
        || info["sessionId"] != info["id"]
        || ["parentThreadId", "attachedToThreadId", "forkedFromId"]
            .iter()
            .any(|k| info.get(k) != Some(&Value::Null))
    {
        return Err(attended());
    }
    Ok(())
}

fn check_turn(info: &Value, turns: &[Value], require_live: bool) -> Result<()> {
    let live = busy(info, turns)?;
    if require_live
        && (!live
            || info["status"]["type"] == "idle"
            || !turns.first().is_some_and(|turn| {
                turn["id"].as_str().is_some_and(|id| !id.is_empty())
                    && turn["itemsView"] == "notLoaded"
                    && turn.get("completedAt") == Some(&Value::Null)
                    && ongoing(turn)
            }))
    {
        return Err(attended());
    }
    Ok(())
}

pub(super) fn verify_target(
    server: &mut Server,
    thread: &str,
    cwd: &Path,
    account: &str,
    issued: Option<u64>,
    fixture: bool,
) -> Result<()> {
    let (verified, info) = inspect(server, thread)?;
    if verified.cwd != cwd || verified.account != account {
        return Err(mismatch());
    }
    // The isolated debug host predates Desktop metadata and can stand in
    // for a registration without running a model turn.
    if !fixture || info.get("source").is_some() || info.get("createdAt").is_some() {
        desktop_metadata(&info, issued.unwrap_or_default())?;
    }
    // This proof needs a status only. Do not load messages or tool outputs.
    let page = server.call(
        "thread/turns/list",
        json!({"threadId":thread,"sortDirection":"desc","itemsView":"notLoaded","limit":1}),
    )?;
    if server.pending.is_some() {
        return Err(approval());
    }
    let turns = page["data"]
        .as_array()
        .filter(|a| a.len() <= 1)
        .ok_or_else(protocol)?;
    check_turn(&info, turns, issued.is_some() && !fixture)
}

fn isolated_fixture() -> bool {
    cfg!(debug_assertions)
        && std::env::var_os("TH_TEST_CODEX_DIR")
            .is_some_and(|dir| !dir.is_empty() && std::env::var_os("HOME") == Some(dir))
}

/// Resolve a previously registered destination from any initiating desktop.
/// Ordinary peer-ID sends keep their original queue admission rules.
pub(in crate::agent) fn verify_desktop_destination(
    thread: &str,
    cwd: &Path,
    account: &str,
) -> Result<()> {
    if !th_mailbox::valid_id(thread) {
        return Err(mismatch());
    }
    verify_target(
        &mut super::open(false)?,
        thread,
        cwd,
        account,
        None,
        isolated_fixture(),
    )
}

pub(in crate::agent) fn verify_desktop(
    thread: &str,
    cwd: &Path,
    account: &str,
    issued: u64,
) -> Result<()> {
    if !th_mailbox::valid_id(thread)
        || !matches!(source()?, Source::Codex(id) if id.to_str() == Some(thread))
    {
        return Err(attended());
    }
    let fixture = isolated_fixture();
    let mut server = open_with(
        false,
        if fixture {
            super::codex_command
        } else {
            native_command
        },
    )?;
    verify_target(&mut server, thread, cwd, account, Some(issued), fixture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_signed_native_tool_inside_its_own_desktop_can_accept() {
        let contents = Path::new("/Apps With Spaces/ChatGPT.app/Contents");
        let cli = contents.join("Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex");
        let tree = |pid| match pid {
            6 => Ok((5, "/bin/zsh".into())),
            5 => Ok((4, cli.clone())),
            4 => Ok((3, contents.join("Frameworks/Embedded Helper"))),
            3 => Ok((1, contents.join("MacOS/ChatGPT"))),
            _ => Err(attended()),
        };
        let signed = |pid, id: &str| match (pid, id) {
            (5, "codex") | (4, "com.openai.codex.helper") | (3, "com.openai.codex") => Ok(()),
            _ => Err(attended()),
        };
        assert_eq!(desktop_cli(6, tree, signed).unwrap(), cli);
        for actor in 3..=5 {
            assert!(
                desktop_cli(6, tree, |p, id| {
                    if p == actor {
                        Err(attended())
                    } else {
                        signed(p, id)
                    }
                })
                .is_err()
            );
            assert!(
                desktop_cli(
                    6,
                    |p| {
                        let (next, path) = tree(p)?;
                        if p == actor {
                            Ok((
                                next,
                                Path::new("/Other").join(path.strip_prefix(contents).unwrap()),
                            ))
                        } else {
                            Ok((next, path))
                        }
                    },
                    signed
                )
                .is_err()
            );
        }
        for path in ["/tmp/codex", "/usr/bin/python3", "/bin/bash-wrapped"] {
            assert!(
                desktop_cli(
                    6,
                    |p| if p == 6 {
                        Ok((5, path.into()))
                    } else {
                        tree(p)
                    },
                    signed
                )
                .is_err()
            );
        }
        assert!(desktop_cli(6, |p| Ok((p + 1, "/bin/sh".into())), signed).is_err());
    }

    #[test]
    fn registration_requires_a_live_native_turn_without_waiting_approval() {
        let mut turn =
            json!({"id":"one","status":"interrupted","completedAt":null,"itemsView":"notLoaded"});
        let info = json!({"status":{"type":"notLoaded"}});
        let active =
            |host: &Value, turn: &Value| check_turn(host, std::slice::from_ref(turn), true);
        active(&info, &turn).unwrap();
        assert!(check_turn(&info, &[], true).is_err());
        assert!(active(&json!({"status":{"type":"idle"}}), &turn).is_err());
        let waiting = json!({"status":{"type":"active","activeFlags":["waitingOnApproval"]}});
        assert_eq!(
            active(&waiting, &turn).unwrap_err().code,
            "AGENT_HOST_APPROVAL"
        );
        turn["completedAt"] = json!(10);
        assert_eq!(active(&info, &turn).unwrap_err().code, "AGENT_HOST_STOPPED");
        assert_eq!(
            check_turn(&info, std::slice::from_ref(&turn), false)
                .unwrap_err()
                .code,
            "AGENT_HOST_STOPPED"
        );
        turn["status"] = json!("inProgress");
        assert!(active(&info, &turn).is_err());
        turn["status"] = json!("completed");
        assert!(active(&info, &turn).is_err());
        check_turn(&info, &[turn], false).unwrap();
    }

    #[test]
    fn an_interactive_listing_alone_does_not_prove_a_desktop_conversation() {
        let original = json!({
            "id":"thread","sessionId":"thread","originator":"Codex Desktop",
            "source":"vscode","ephemeral":false,"parentThreadId":null,"createdAt":120,
            "attachedToThreadId":null,"forkedFromId":null
        });
        desktop_metadata(&original, 120).unwrap();
        desktop_metadata(&original, 119).unwrap();
        assert!(desktop_metadata(&original, 121).is_err());
        for (key, value) in [
            ("createdAt", Value::Null),
            ("createdAt", json!("120")),
            ("originator", json!("th")),
            ("originator", Value::Null),
            ("source", json!("exec")),
            ("source", json!("cli")),
            ("source", json!({"subAgent":"review"})),
            ("ephemeral", json!(true)),
            ("sessionId", json!("parent")),
            ("parentThreadId", json!("parent")),
            ("attachedToThreadId", json!("parent")),
            ("forkedFromId", json!("parent")),
        ] {
            let mut info = original.clone();
            info[key] = value;
            assert!(desktop_metadata(&info, 120).is_err(), "accepted {key}");
        }
    }
}
