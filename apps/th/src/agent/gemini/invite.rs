//! A project anchor can open a fresh root. Only the new root's own
//! authenticated terminal can enroll it, even after a lost AX receipt.
use super::{
    Binding, Host, adapter, denied, desktop, lock, problem, read_window, response, worker,
};
use crate::{Error, Result, cli, daemon, update, workspace};
use nix::unistd::{Uid, User};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::Path,
    process::Command,
};
use th_mailbox::valid_id;

// Keep paths local. A different executable or profile cannot claim the
// invitation even if a process can read or copy the reference.
pub(in crate::agent) fn client_identity() -> Result<[u8; 32]> {
    fingerprint(&workspace::home()?, &env::current_exe()?)
}

fn fingerprint(home: &Path, binary: &Path) -> Result<[u8; 32]> {
    let home = home.canonicalize()?;
    let binary = binary.canonicalize()?;
    let file = binary.metadata()?;
    if Uid::current() != Uid::effective() || !home.is_dir() || !file.is_file() {
        return Err(denied());
    }
    Ok(Sha256::new()
        .chain_update(b"th/gemini/registration-client/1\0")
        .chain_update(Uid::effective().as_raw().to_le_bytes())
        .chain_update(home.as_os_str().as_encoded_bytes())
        .chain_update([0])
        .chain_update(binary.as_os_str().as_encoded_bytes())
        .chain_update([0])
        .chain_update(cli::VERSION)
        .chain_update(file.dev().to_le_bytes())
        .chain_update(file.ino().to_le_bytes())
        .chain_update(file.len().to_le_bytes())
        .chain_update(file.mtime().to_le_bytes())
        .chain_update(file.mtime_nsec().to_le_bytes())
        .finalize()
        .into())
}

fn client_required() -> Error {
    Error::new(
        4,
        "AGENT_HOST_UNSUPPORTED",
        "Automatic Gemini invitations need the current managed client in the OS user's home. Use attended registration with the original client and profile.",
    )
    .data(json!({"step":"managed_client"}))
}

// Never put a private HOME, arbitrary executable path or sender text in
// Gemini. Pin the active managed release on both sides of the exchange.
fn managed_client(home: &Path) -> Result<()> {
    let uid = Uid::current();
    let binary = home.join(".th/releases").join(cli::VERSION).join("th");
    if !cfg!(target_os = "macos")
        || uid != Uid::effective()
        || !User::from_uid(uid).is_ok_and(|u| u.is_some_and(|u| u.dir == home))
        || !update::managed()
        || !daemon::private_file(&binary).unwrap_or(false)
    {
        return Err(client_required());
    }
    Ok(())
}

fn notice(id: &str) -> Result<String> {
    if !valid_id(id) {
        return Err(denied());
    }
    Ok(format!(
        r#"[th] Local Gemini Desktop invitation. No task or team permissions. Registration allows local peers to wake this conversation and use model quota. If permitted, run only this standalone command in this project's native terminal and wait: TH_AUTO_UPDATE=0 "$HOME/.th/releases/{}/th" agent register --invitation {id} --json"#,
        cli::VERSION
    ))
}

pub(super) fn valid_notice(text: &str) -> bool {
    text.strip_suffix(" --json")
        .and_then(|line| line.rsplit_once(' '))
        .is_some_and(|(_, id)| notice(id).is_ok_and(|fixed| fixed == text))
}

const REGISTER: &str = "th agent register --invitation ";

pub(in crate::agent) fn attended_notice(id: &str) -> Result<String> {
    if !valid_id(id) {
        return Err(denied());
    }
    Ok(format!("{REGISTER}{id}"))
}

pub(super) fn valid_attended(text: &str) -> bool {
    text.strip_prefix(REGISTER).is_some_and(valid_id)
}

// Compare project identities, never titles or local profile names. Two
// different app launches need a fresh review of the original attempt.
pub(in crate::agent) fn same_project(anchor: &Binding, peer: &Binding) -> bool {
    let (Host::Gemini(a), Host::Gemini(b)) = (&anchor.host, &peer.host) else {
        return false;
    };
    anchor.valid_address()
        && peer.valid_address()
        && anchor.project == anchor.cwd
        && peer.project == peer.cwd
        && anchor.project == peer.project
        && anchor.account == peer.account
        && a.project == b.project
        && a.pid == b.pid
        && a.trajectory != b.trajectory
        && anchor.thread != peer.thread
}

pub(in crate::agent) fn start_invite(
    anchor: &Binding,
    invite: &str,
    on_press: &mut dyn FnMut() -> Result<()>,
) -> Result<String> {
    let body = notice(invite)?;
    let home = workspace::home()?;
    managed_client(&home)?;
    if anchor.project != anchor.cwd
        || !anchor.project.is_dir()
        || anchor.project.canonicalize()? != anchor.project
    {
        return Err(denied());
    }
    let _window = lock("gemini-window")?;
    let mut cmd = adapter(anchor, "invite", &body)?;
    cmd.process_group(0);
    submit(cmd, anchor, &mut || {
        managed_client(&home)
            .map_err(|_| denied().data(json!({"step":"managed_client_changed"})))?;
        on_press()
    })
}

fn submit(
    cmd: Command,
    anchor: &Binding,
    permit: &mut dyn FnMut() -> Result<()>,
) -> Result<String> {
    let mut issued = false;
    let result = worker::send(cmd, &mut || {
        permit()?;
        issued = true;
        Ok(())
    });
    if !issued {
        let out = result?;
        // A receipt before the handshake can only report a blocker.
        return Err(response(&out.stdout, &anchor.account)
            .err()
            .unwrap_or_else(denied));
    }
    // Once the durable intent is recorded, even EOF or a new draft cannot
    // rule out a submitted turn. Never invite a second time on this path.
    let uncertain = || problem("uncertain");
    let out = result.map_err(|e| {
        if e.data["shutdown_uncertain"] == true {
            e
        } else {
            uncertain()
        }
    })?;
    let (account, thread) = std::str::from_utf8(&out.stdout)
        .ok()
        .and_then(|line| line.strip_suffix('\n'))
        .and_then(|line| line.split_once(' '))
        .ok_or_else(uncertain)?;
    if !out.status.success()
        || account != anchor.account
        || !valid_id(thread)
        || thread == anchor.thread
    {
        return Err(uncertain());
    }
    Ok(thread.into())
}

pub(in crate::agent) fn verify_invite(b: &Binding, invite: &str) -> Result<()> {
    let body = notice(invite)?;
    managed_client(&workspace::home()?)?;
    verify_first(b, "admit", &body)
}

pub(in crate::agent) fn verify_attended(b: &Binding, invite: &str) -> Result<()> {
    verify_first(b, "attended", &attended_notice(invite)?)
}

fn verify_first(b: &Binding, mode: &str, body: &str) -> Result<()> {
    let _guard = read_window()?;
    match desktop(b, mode, body)?.1.as_str() {
        "running" => Ok(()),
        reason @ ("approval" | "stopped") => Err(problem(reason)),
        _ => Err(denied()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{gemini::Desktop, store::uuid};

    fn anchor() -> Binding {
        Binding {
            host: Host::Gemini(Desktop {
                pid: 10,
                helper: 11,
                project: uuid(),
                trajectory: [1; 32],
            }),
            thread: uuid(),
            project: "/project".into(),
            cwd: "/project".into(),
            account: "a".repeat(64),
        }
    }

    #[test]
    fn private_profiles_require_attended_registration() {
        let dir = tempfile::tempdir().unwrap();
        let e = managed_client(dir.path()).unwrap_err();
        assert_eq!(e.code, "AGENT_HOST_UNSUPPORTED");
        assert_eq!(e.data, json!({"step":"managed_client"}));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_attended_registration_still_requires_the_original_client_and_home() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let bin = home.path().join("th");
        let copy = other.path().join("th");
        let link = home.path().join("current");
        std::fs::write(&bin, "fixture").unwrap();
        std::fs::write(&copy, "fixture").unwrap();
        std::os::unix::fs::symlink(&bin, &link).unwrap();
        let id = fingerprint(home.path(), &bin).unwrap();
        assert_eq!(fingerprint(home.path(), &link).unwrap(), id);
        assert_ne!(fingerprint(other.path(), &bin).unwrap(), id);
        assert_ne!(fingerprint(home.path(), &copy).unwrap(), id);
        assert!(fingerprint(home.path(), other.path()).is_err());
        let invitation = uuid();
        let command = attended_notice(&invitation).unwrap();
        assert_eq!(
            command,
            format!("th agent register --invitation {invitation}")
        );
        assert!(super::super::valid_input("attended", &command));
        assert!(!super::super::valid_input("invite", &command));
        assert!(!super::super::valid_input(
            "attended",
            &notice(&invitation).unwrap()
        ));
        assert!(attended_notice("not-an-id").is_err());
    }

    #[test]
    fn invitation_has_one_exact_command_and_no_custom_text() {
        let id = uuid();
        let body = notice(&id).unwrap();
        assert!(body.contains(&format!(
            r#"TH_AUTO_UPDATE=0 "$HOME/.th/releases/{}/th" agent register --invitation {id} --json"#,
            cli::VERSION
        )));
        for bad in [
            "",
            "private text",
            "a; command",
            "D3F78E55-99B0-4324-8C6C-2468C8E7FB58",
        ] {
            assert!(notice(bad).is_err());
        }
        for mode in ["invite", "admit"] {
            assert!(super::super::valid_input(mode, &body));
            for bad in [
                body.replace("$HOME", "/private"),
                body.replace(&id, "arbitrary"),
                body.replace("--invitation", "--team"),
                format!("{body}\nmore"),
                format!("[th] {id} --json"),
            ] {
                assert!(!super::super::valid_input(mode, &bad));
            }
        }
    }

    #[test]
    fn a_new_root_keeps_the_same_native_project_account_and_desktop() {
        let anchor = anchor();
        let Host::Gemini(old) = anchor.host.clone() else {
            unreachable!()
        };
        let host = Desktop {
            trajectory: [2; 32],
            ..old.clone()
        };
        let peer = Binding {
            host: Host::Gemini(host.clone()),
            thread: uuid(),
            ..anchor.clone()
        };
        assert!(same_project(&anchor, &peer));
        for rejected in [
            Binding {
                thread: anchor.thread.clone(),
                ..peer.clone()
            },
            Binding {
                host: Host::Gemini(old),
                ..peer.clone()
            },
            Binding {
                host: Host::Codex,
                ..peer.clone()
            },
            Binding {
                account: "other".into(),
                ..peer.clone()
            },
            Binding {
                cwd: "/project/subdir".into(),
                ..peer.clone()
            },
            Binding {
                cwd: "/other".into(),
                project: "/other".into(),
                ..peer.clone()
            },
            Binding {
                host: Host::Gemini(Desktop {
                    pid: 20,
                    ..host.clone()
                }),
                ..peer.clone()
            },
            Binding {
                host: Host::Gemini(Desktop {
                    project: uuid(),
                    ..host
                }),
                ..peer
            },
        ] {
            assert!(!same_project(&anchor, &rejected));
        }
    }

    fn worker(prelude: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.env_clear().args(["-c", prelude]);
        command
    }

    #[test]
    fn refusal_during_preparation_cannot_press_send() {
        let anchor = anchor();
        let mut refuse = || Err(denied());
        let dir = tempfile::tempdir().unwrap();
        let mut script =
            worker("echo ready; if read -r x; then : > effect; else : > cancelled; fi");
        script.current_dir(dir.path());
        let error = submit(script, &anchor, &mut refuse).unwrap_err();
        assert_eq!(error.code, "AGENT_ACCESS_REQUIRED");
        assert!(dir.path().join("cancelled").is_file());
        assert!(!dir.path().join("effect").exists());
        let err = submit(worker("echo project_link"), &anchor, &mut || {
            panic!("unexpected grant")
        })
        .unwrap_err();
        assert_eq!(err.code, "AGENT_HOST_UNSUPPORTED");
        assert_eq!(err.data["step"], "project_link");
        for early in ["echo draft", "echo locked", "echo focus", "echo busy"] {
            let error =
                submit(worker(early), &anchor, &mut || panic!("unexpected grant")).unwrap_err();
            assert_eq!(error.code, "AGENT_HOST_PAUSED");
        }
        let mut early = worker("echo \"$TOKEN $NEW\"");
        early.env("TOKEN", &anchor.account).env("NEW", uuid());
        assert!(submit(early, &anchor, &mut || panic!("unexpected grant")).is_err());
    }

    #[test]
    fn only_one_verified_fresh_thread_receipt_can_follow_a_permit() {
        let anchor = anchor();
        let thread = uuid();
        let dir = tempfile::tempdir().unwrap();
        for (result, complete) in [
            ("echo \"$TOKEN $NEW\"", true),
            ("echo \"$TOKEN $OLD\"", false),
            ("echo \"$OTHER $NEW\"", false),
            ("echo \"$TOKEN $NEW\"; echo ready", false),
            ("echo \"$TOKEN $NEW\"; exit 1", false),
            ("echo draft", false),
            ("echo project_link", false),
            ("exit 42", false),
        ] {
            let script = format!(
                r#"echo ready; read -r x && test "$x" = press || exit 1; echo effect >> effects; {result}"#
            );
            let mut cmd = worker(&script);
            cmd.current_dir(dir.path())
                .env("TOKEN", &anchor.account)
                .env("OTHER", "b".repeat(64))
                .env("OLD", &anchor.thread)
                .env("NEW", &thread);
            let mut permits = 0;
            let outcome = submit(cmd, &anchor, &mut || {
                permits += 1;
                Ok(())
            });
            assert_eq!(permits, 1);
            if complete {
                assert_eq!(outcome.unwrap(), thread);
            } else {
                assert_eq!(outcome.unwrap_err().code, "AGENT_OUTCOME_UNCERTAIN");
            }
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("effects")).unwrap(),
            "effect\n".repeat(8)
        );
    }
}
