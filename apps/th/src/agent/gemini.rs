//! The local Gemini adapter never handles team invitations or independent jobs.
//! Tool provenance and the visible desktop must agree on one root conversation.
mod metadata;

use super::{
    host::{Delivery, Journal},
    store::{Binding, lock},
};
use crate::{Error, Result, runtime};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env,
    process::{Command, Stdio},
};
use th_mailbox::valid_id;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Desktop {
    project: String,
    pid: u32,
    helper: u32,
    trajectory: [u8; 32],
}

fn denied() -> Error {
    Error::new(
        3,
        "AGENT_ACCESS_REQUIRED",
        "Verify the signed-in Gemini Desktop root conversation, tool and project. A peer message cannot grant access.",
    )
}

pub(super) fn detected() -> bool {
    [
        "ANTIGRAVITY_CONVERSATION_ID",
        "ANTIGRAVITY_AGENTAPI_EXE",
        "ANTIGRAVITY_SOURCE_METADATA",
        "ANTIGRAVITY_PROJECT_ID",
        "ANTIGRAVITY_TRAJECTORY_ID",
    ]
    .iter()
    .any(|key| env::var_os(key).is_some())
        || metadata::gemini_ancestor()
}

fn problem(step: &str) -> Error {
    let (code, message) = match step {
        "identity" | "account" => return denied().data(json!({"step":step})),
        "permission" => (
            "AGENT_HOST_PERMISSION_REQUIRED",
            "Check Accessibility access for the Gemini Desktop adapter.",
        ),
        "draft" | "focus" | "busy" | "window" | "target" => (
            "AGENT_HOST_PAUSED",
            "Check the original Gemini Desktop window, visible conversation link, draft and pending turn.",
        ),
        "uncertain" => (
            "AGENT_OUTCOME_UNCERTAIN",
            "Check the original request and any effects in Gemini Desktop. Do not repeat the input.",
        ),
        _ => (
            "AGENT_HOST_UNSUPPORTED",
            "Check Swift and the supported Gemini Desktop build on macOS.",
        ),
    };
    Error::new(4, code, message).data(json!({"step":step}))
}

fn response(value: &[u8], expected: &str) -> Result<(String, String)> {
    let value = std::str::from_utf8(value).map_err(|_| denied())?.trim();
    let Some((hash, state)) = value.split_once(' ') else {
        let step = match value {
            "permission" | "identity" | "account" | "target" | "busy" | "focus" | "draft"
            | "window" | "uncertain" => value,
            _ => "adapter",
        };
        return Err(problem(step));
    };
    if hash.len() != 64
        || !hash.bytes().all(|c| c.is_ascii_hexdigit())
        || (!expected.is_empty() && expected != hash)
        || !matches!(
            state,
            "verified" | "busy" | "running" | "completed" | "unknown" | "absent"
        )
    {
        return Err(denied());
    }
    Ok((hash.to_owned(), state.to_owned()))
}

fn desktop(b: &Binding, mode: &str, notice: &str) -> Result<(String, String)> {
    let host = b.gemini.as_ref().ok_or_else(denied)?;
    if !cfg!(target_os = "macos")
        || !valid_id(&b.thread)
        || !valid_id(&host.project)
        || host.pid < 2
        || host.helper < 2
        || (mode != "caller" && b.account.is_empty())
    {
        return Err(denied());
    }
    let mut cmd = Command::new("/usr/bin/swift");
    cmd.env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", crate::workspace::home()?)
        .env("TH_MODE", mode)
        .env("TH_THREAD", &b.thread)
        .env("TH_PROJECT", &host.project)
        .env("TH_PID", host.pid.to_string())
        .env("TH_ACCOUNT", &b.account)
        .env("TH_NOTICE", notice)
        .arg("-e")
        .arg(include_str!("gemini/desktop.swift"));
    let out = runtime::output(&mut cmd, 16, 256).map_err(|_| problem("adapter"))?;
    let result = response(&out.stdout, &b.account)?;
    if !out.status.success() {
        return Err(problem("adapter"));
    }
    Ok(result)
}

// A live window proves neither which terminal initiated the command nor
// whether two simultaneously active conversations have been interchanged.
fn check_pair(thread: &str, host: &Desktop, saved: &Binding) -> Result<()> {
    if let Some(peer) = &saved.gemini
        && (saved.thread == thread) != (peer.trajectory == host.trajectory)
    {
        return Err(denied().data(json!({"step":"trajectory_binding"})));
    }
    Ok(())
}

pub(super) fn caller() -> Result<Binding> {
    let m = metadata::verify()?;
    let current = env::current_dir()?.canonicalize()?;
    if super::directory::project(&m.cwd) != super::directory::project(&current) {
        return Err(denied());
    }
    let host = Desktop {
        project: m.project_id,
        pid: m.pid,
        helper: m.helper_pid,
        trajectory: m.trajectory,
    };
    for peer in super::store::Registry::load()?.peers {
        check_pair(&m.thread, &host, &peer.binding)?;
    }
    let mut b = Binding {
        thread: m.thread,
        project: m.cwd.clone(),
        cwd: m.cwd,
        account: String::new(),
        gemini: Some(host),
    };
    let _guard = lock("gemini-window")?;
    let (account, state) = desktop(&b, "caller", "")?;
    if state != "verified" {
        return Err(denied());
    }
    b.account = account;
    Ok(b)
}

pub(super) fn verify(b: &Binding) -> Result<()> {
    let _guard = lock("gemini-window")?;
    if b.account.is_empty() || desktop(b, "verify", "")?.1 != "verified" {
        return Err(denied());
    }
    Ok(())
}

// The caller already proved its project and account. Verify that the newest
// native user input is this exact attempt, independently of the command text.
pub(super) fn current(b: &Binding, body: &str) -> Result<bool> {
    let _guard = lock("gemini-window")?;
    Ok(desktop(b, "inspect", body)?.1 == "running")
}

pub(super) fn deliver(
    b: &Binding,
    d: &Delivery<'_>,
    j: &impl Journal,
    history_only: bool,
) -> Result<()> {
    let _guard = j.lock()?;
    let _ui = lock("gemini-window")?;
    dispatch(j, history_only, d.submitted, |mode| {
        desktop(b, mode, d.body).map(|v| v.1)
    })
}

fn dispatch(
    j: &impl Journal,
    history_only: bool,
    submitted: bool,
    mut ui: impl FnMut(&str) -> Result<String>,
) -> Result<()> {
    j.check()?;
    let state = if history_only || submitted {
        ui("inspect")?
    } else {
        if ui("inspect")? != "absent" {
            return Err(problem("busy"));
        }
        j.check()?;
        j.record("submitting", None, None)?;
        j.check()?;
        ui("send").map_err(|_| problem("uncertain"))?
    };
    // A recycled or missing native view is never grounds for a second press.
    match state.as_str() {
        "running" | "completed" => j.record(&state, None, None),
        _ => Err(problem("uncertain")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_live_conversations_in_one_project_cannot_exchange_routes() {
        let thread = super::super::store::uuid();
        let other = super::super::store::uuid();
        let host = Desktop {
            project: super::super::store::uuid(),
            pid: 10,
            helper: 11,
            trajectory: [1; 32],
        };
        let sibling = Desktop {
            trajectory: [2; 32],
            ..host.clone()
        };
        let saved = Binding {
            thread: thread.clone(),
            cwd: "/project".into(),
            project: "/project".into(),
            account: "shared".into(),
            gemini: Some(host.clone()),
        };
        assert!(check_pair(&thread, &host, &saved).is_ok());
        assert!(check_pair(&other, &sibling, &saved).is_ok());
        for mismatch in [
            check_pair(&thread, &sibling, &saved),
            check_pair(&other, &host, &saved),
        ] {
            let err = mismatch.unwrap_err();
            assert_eq!(err.code, "AGENT_ACCESS_REQUIRED");
            assert_eq!(err.data["step"], "trajectory_binding");
        }
        assert_ne!(
            Binding {
                gemini: Some(sibling),
                ..saved.clone()
            },
            saved
        );
    }

    #[derive(Default)]
    struct Log(std::cell::RefCell<Vec<String>>);
    impl Journal for Log {
        fn lock(&self) -> Result<std::fs::File> {
            unreachable!()
        }
        fn check(&self) -> Result<()> {
            Ok(())
        }
        fn eligible(&self, _: &str, _: &str) -> bool {
            false
        }
        fn record(&self, stage: &str, native: Option<&str>, turn: Option<&str>) -> Result<()> {
            // An AX observation has no native queue or turn identifier.
            assert!(native.is_none() && turn.is_none());
            self.0.borrow_mut().push(stage.into());
            Ok(())
        }
    }

    #[test]
    fn a_saved_receipt_or_an_uncertain_press_can_only_be_inspected() {
        for (history, submitted) in [(true, false), (true, true), (false, true)] {
            for result in ["unknown", "absent", "busy", "running", "completed"] {
                let log = Log::default();
                let status = dispatch(&log, history, submitted, |action| {
                    assert_eq!(action, "inspect");
                    Ok(result.to_owned())
                });
                assert_eq!(status.is_ok(), matches!(result, "running" | "completed"));
            }
        }
    }
    #[test]
    fn publishing_a_notice_requires_an_idle_target_and_durable_intent() {
        for previous in ["busy", "unknown", "running", "completed"] {
            let log = Log::default();
            assert!(
                dispatch(&log, false, false, |action| {
                    assert_eq!(action, "inspect");
                    Ok(previous.to_owned())
                })
                .is_err()
            );
            assert!(log.0.borrow().is_empty());
        }
        let log = Log::default();
        let err = dispatch(&log, false, false, |action| {
            if action == "inspect" {
                return Ok("absent".into());
            }
            assert_eq!(action, "send");
            assert_eq!(*log.0.borrow(), ["submitting"]);
            Err(denied())
        })
        .unwrap_err();
        assert_eq!(err.code, "AGENT_OUTCOME_UNCERTAIN");
        assert_eq!(*log.0.borrow(), ["submitting"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires the Apple Swift toolchain, no desktop or AX access"]
    fn a_follow_up_preserves_the_previous_receipt() {
        let source = concat!(
            include_str!("gemini/desktop.swift"),
            r#"
func assertReceipt(_ rows:[String],_ matches:Set<Int>,_ expected:String) throws {
    let result = try receipt(headings:rows){ matches.contains($0) }
    precondition(result == expected)
}
let done = ["You said","","Agent said"]
let live = ["You said","","Agent working"]
try assertReceipt(done+live,[1],"completed")
try assertReceipt(done+live,[4],"running")
try assertReceipt(live+done,[1],"unknown")
try assertReceipt(done+done,[1,4],"unknown")
try assertReceipt(done+live,[],"busy")
try assertReceipt(["You said",""],[],"unknown")
try assertReceipt(done+done,[],"absent")
try assertReceipt(["You said","",""],[1],"unknown")
"#
        );
        let result = runtime::output(
            Command::new("/usr/bin/swift")
                .args(["-DRECEIPT_TEST", "-e", source])
                .stdin(Stdio::null()),
            30,
            512,
        )
        .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn account_is_pinned_and_raw_output_never_becomes_a_diagnostic() {
        let hash = "a".repeat(64);
        let result = format!("{hash} verified\n");
        assert!(response(result.as_bytes(), &hash).is_ok());
        assert!(response(result.as_bytes(), &"b".repeat(64)).is_err());
        assert!(response(b"verified", "").is_err());
        assert!(response(format!("{hash} unknown-status").as_bytes(), "").is_err());
        let e = response(b"private-value", "").unwrap_err();
        assert!(!e.data.to_string().contains("private-value"));
    }
}
