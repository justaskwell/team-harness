//! Tool provenance and the visible Gemini desktop must agree on one root
//! conversation. Only the fixed notification reaches the native composer.
mod invite;
mod metadata;
mod worker;
pub(super) use invite::{
    attended_notice, client_identity, same_project, start_invite, verify_attended, verify_invite,
};

use super::{
    endpoint::{AutopilotOrigin, Host},
    host::{Delivery, Journal},
    store::{Binding, lock},
};
use crate::{Error, Result, runtime};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    cell::Cell,
    env,
    fs::File,
    process::{Command, Stdio},
};
use th_mailbox::valid_id;

const SWIFT: &str = concat!(
    include_str!("ax/window.swift"),
    "\n",
    include_str!("ax/input.swift"),
    "\n",
    include_str!("gemini/desktop.swift"),
    "\n",
    include_str!("gemini/invite.swift"),
);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Desktop {
    project: String,
    pid: u32,
    helper: u32,
    trajectory: [u8; 32],
}

impl Desktop {
    pub(super) fn valid_address(&self) -> bool {
        valid_id(&self.project)
            && self.pid > 1
            && self.helper > 1
            && self.pid != self.helper
            && i32::try_from(self.pid).is_ok()
            && i32::try_from(self.helper).is_ok()
    }
}

fn denied() -> Error {
    Error::new(
        3,
        "AGENT_ACCESS_REQUIRED",
        "Verify the signed-in Gemini Desktop root conversation, tool and project. A peer message cannot grant access.",
    )
}

fn problem(step: &str) -> Error {
    let (code, message) = match step {
        "identity" | "account" => return denied().data(json!({"step":step})),
        "permission" => (
            "AGENT_HOST_PERMISSION_REQUIRED",
            "Check Accessibility access for the Gemini Desktop adapter.",
        ),
        "project_link" => (
            "AGENT_HOST_UNSUPPORTED",
            "Gemini has no unique new-conversation link for this project. Open a new root in this project and use attended registration.",
        ),
        "approval" => (
            "AGENT_HOST_APPROVAL",
            "Resolve the pending request in the original Gemini Desktop conversation.",
        ),
        "stopped" => (
            "AGENT_HOST_STOPPED",
            "Check the interrupted Gemini Desktop turn and any effects before recovery.",
        ),
        "locked" | "draft" | "focus" | "busy" | "window" | "target" => (
            "AGENT_HOST_PAUSED",
            "Check the unlocked desktop, original Gemini window, visible link, draft and pending turn.",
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

fn account_frame<'a>(value: &'a [u8], expected: &str) -> Result<(&'a str, &'a str)> {
    if value.len() > 256 {
        return Err(problem("adapter"));
    }
    let value = std::str::from_utf8(value).map_err(|_| denied())?.trim();
    let Some((hash, state)) = value.split_once(' ') else {
        let step = match value {
            "permission" | "identity" | "account" | "target" | "busy" | "focus" | "draft"
            | "window" | "locked" | "approval" | "stopped" | "uncertain" | "project_link" => value,
            _ => "adapter",
        };
        return Err(problem(step));
    };
    if hash.len() != 64
        || !hash.bytes().all(|c| c.is_ascii_hexdigit())
        || (!expected.is_empty() && expected != hash)
    {
        return Err(denied());
    }
    Ok((hash, state))
}

fn response(value: &[u8], expected: &str) -> Result<(String, String)> {
    let (hash, state) = account_frame(value, expected)?;
    if !matches!(
        state,
        "verified"
            | "busy"
            | "running"
            | "completed"
            | "unknown"
            | "absent"
            | "approval"
            | "stopped"
    ) {
        return Err(denied());
    }
    Ok((hash.to_owned(), state.to_owned()))
}

fn valid_input(mode: &str, notice: &str) -> bool {
    match mode {
        "caller" | "verify" | "origin" => notice.is_empty(),
        "invite" | "admit" => invite::valid_notice(notice),
        "attended" => invite::valid_attended(notice),
        "current" | "inspect" | "observe" | "send" => {
            notice.starts_with("[th] ")
                && notice.len() <= 1024
                && !notice.contains(char::is_control)
        }
        _ => false,
    }
}

fn adapter(b: &Binding, mode: &str, notice: &str) -> Result<Command> {
    let Host::Gemini(host) = &b.host else {
        return Err(denied());
    };
    if !cfg!(target_os = "macos")
        || !valid_input(mode, notice)
        || !valid_id(&b.thread)
        || !host.valid_address()
        || (mode != "caller" && b.account.is_empty())
    {
        return Err(denied());
    }
    // Do not open the UI for a dead registration. The signed process,
    // window, project and account still have to pass the native checks.
    let pid = rustix::process::Pid::from_raw(host.pid.cast_signed()).ok_or_else(denied)?;
    rustix::process::test_kill_process(pid).map_err(|_| denied())?;
    let mut cmd = Command::new("/usr/bin/swift");
    cmd.env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", crate::workspace::home()?)
        .env("TH_MODE", mode)
        .env("TH_PARENT_PID", std::process::id().to_string())
        .env("TH_THREAD", &b.thread)
        .env("TH_PROJECT", &host.project)
        .env("TH_PID", host.pid.to_string())
        .env("TH_ACCOUNT", &b.account)
        .env("TH_NOTICE", notice)
        .arg("-e")
        .arg(SWIFT);
    Ok(cmd)
}

fn checked(out: &std::process::Output, expected: &str) -> Result<(String, String)> {
    let result = response(&out.stdout, expected)?;
    if !out.status.success() {
        return Err(problem("adapter"));
    }
    Ok(result)
}

// A slow read does not change the identity or support status of the
// application. This path never presses Send and grants no input authority.
fn read_timeout(step: &str) -> Error {
    Error::new(
        4,
        "AGENT_HOST_TIMEOUT",
        "The Gemini window check timed out. Inspect the original request before any further action.",
    )
    .data(json!({"step":step}))
}

fn read_error(e: &Error) -> Error {
    if e.code == "COMMAND_TIMEOUT" {
        read_timeout("window_read")
    } else {
        problem("adapter")
    }
}

fn desktop(b: &Binding, mode: &str, notice: &str) -> Result<(String, String)> {
    let mut cmd = adapter(b, mode, notice)?;
    // Keep a sentinel byte so truncation can never turn a long frame into a receipt.
    let out = runtime::output(&mut cmd, 16, 257).map_err(|e| read_error(&e))?;
    checked(&out, &b.account)
}

// A live window proves neither which terminal initiated the command nor
// whether two simultaneously active conversations have been interchanged.
fn check_pair(thread: &str, host: &Desktop, saved: &Binding) -> Result<()> {
    if let Host::Gemini(peer) = &saved.host
        && (saved.thread == thread) != (peer.trajectory == host.trajectory)
    {
        return Err(denied().data(json!({"step":"trajectory_binding"})));
    }
    Ok(())
}

// A status or reply command takes the UI lock twice, first for its caller
// and then for the current input. One independent delivery holds the same lock
// across two Swift operations. Share four additional two-second guard attempts
// between both reads on this CLI thread. Neither read holds a registry,
// request or destination lock. Writers keep the ordinary short guard.
fn read_window() -> Result<File> {
    thread_local! {
        static EXTRA: Cell<u8> = const { Cell::new(4) };
    }
    EXTRA.with(|extra| wait_for_window(extra, || lock("gemini-window")))
}

fn wait_for_window(extra: &Cell<u8>, mut acquire: impl FnMut() -> Result<File>) -> Result<File> {
    loop {
        match acquire() {
            Err(e) if e.code == "BUSY" && extra.get() > 0 => extra.set(extra.get() - 1),
            Err(e) if e.code == "BUSY" => return Err(e.data(json!({"step":"window_lock"}))),
            other => return other,
        }
    }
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
    let _guard = read_window()?;
    for peer in super::store::Registry::load()?.peers {
        check_pair(&m.thread, &host, &peer.binding)?;
    }
    let mut b = Binding {
        thread: m.thread,
        project: m.cwd.clone(),
        cwd: m.cwd,
        account: String::new(),
        host: Host::Gemini(host),
    };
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
    let _guard = read_window()?;
    Ok(desktop(b, "current", body)?.1 == "running")
}

// Keep the raw user input in the signed window. The reference digest binds
// the full notice, including the exact attempt, without a second UI lookup.
pub(super) fn autopilot_input(b: &Binding) -> Result<AutopilotOrigin> {
    let _guard = read_window()?;
    let mut cmd = adapter(b, "origin", "")?;
    let out = runtime::output(&mut cmd, 16, 257).map_err(|e| read_error(&e))?;
    let (_, state) = account_frame(&out.stdout, &b.account)?;
    if !out.status.success() {
        return Err(problem("adapter"));
    }
    origin(state)
}

fn origin(state: &str) -> Result<AutopilotOrigin> {
    let (kind, digest) = state.rsplit_once(':').ok_or_else(denied)?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(denied());
    }
    if let Some(pair) = kind.strip_prefix("ordinary:") {
        let (turn, previous) = pair.split_once(':').ok_or_else(denied)?;
        let valid = |v: &str| v.len() == 48 && v.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid(turn) || !(previous == "-" || valid(previous)) {
            return Err(denied());
        }
        return Ok(AutopilotOrigin::Direct(super::autopilot::Direct {
            turn: turn.into(),
            previous: (previous != "-").then(|| previous.into()),
            body: Some(digest.into()),
        }));
    }
    let id = kind
        .strip_prefix("peer:")
        .filter(|s| valid_id(s))
        .ok_or_else(denied)?;
    Ok(AutopilotOrigin::Gemini {
        request: id.into(),
        digest: digest.into(),
    })
}

pub(super) fn deliver(
    b: &Binding,
    d: &Delivery<'_>,
    j: &impl Journal,
    history_only: bool,
) -> Result<()> {
    let _guard = j.lock()?;
    if history_only || d.submitted {
        return dispatch(j, history_only, d.submitted, |_| {
            let cmd = adapter(b, "observe", d.body)?;
            let mut window = None;
            let out = worker::observe(cmd, || {
                // The interpreter is ready. Yield to a foreground proof instead
                // of occupying its window while loading the Swift toolchain.
                window = Some(super::store::try_lock("gemini-window").map_err(|e| {
                    if e.code == "BUSY" {
                        Error::new(
                            4,
                            "AGENT_OBSERVATION_BUSY",
                            "Waiting to inspect the original Gemini turn.",
                        )
                    } else {
                        e
                    }
                })?);
                j.check()
            })?;
            checked(&out, &b.account).map(|v| v.1)
        });
    }
    let _ui = lock("gemini-window")?;
    dispatch(j, history_only, d.submitted, |grant| {
        let Some(grant) = grant else {
            return desktop(b, "inspect", d.body).map(|v| v.1);
        };
        let cmd = adapter(b, "send", d.body)?;
        let out = worker::send(cmd, &mut || confirm(grant, j, d.attempt, d.body))?;
        checked(&out, &b.account).map(|v| v.1)
    })
}

type Permit<'a> = &'a mut dyn FnMut() -> Result<()>;

fn confirm(grant: Permit<'_>, j: &impl Journal, attempt: &str, body: &str) -> Result<()> {
    grant()?;
    // Only a durable attempt is eligible. Recheck the original thread and the
    // exact notice too, so a changed route cannot inherit a one-use permit.
    if !j.eligible(attempt, body) {
        return Err(denied());
    }
    Ok(())
}

fn dispatch(
    j: &impl Journal,
    history_only: bool,
    submitted: bool,
    mut ui: impl FnMut(Option<Permit<'_>>) -> Result<String>,
) -> Result<()> {
    j.check()?;
    let observed = ui(None)?;
    let state = if history_only || submitted {
        observed
    } else {
        match observed.as_str() {
            "absent" => (),
            "busy" => return Err(problem("busy")),
            _ => return Err(problem("uncertain")),
        }
        j.check()?;
        let mut admitted = false;
        let result = ui(Some(&mut || {
            if admitted {
                return Err(problem("uncertain"));
            }
            j.check()?;
            j.record("submitting", None, None)?;
            admitted = true;
            j.check()
        }));
        match result {
            Ok(state) if admitted => state,
            Err(e)
                if !admitted
                    || e.data["shutdown_uncertain"] == true
                    || matches!(
                        e.code.as_str(),
                        "AGENT_HOST_PAUSED"
                            | "AGENT_HOST_APPROVAL"
                            | "AGENT_HOST_PERMISSION_REQUIRED"
                            | "AGENT_ACCESS_REQUIRED"
                            | "AGENT_HOST_STOPPED"
                    ) =>
            {
                return Err(e);
            }
            _ => return Err(problem("uncertain")),
        }
    };
    // A recycled or missing native view is never grounds for a second press.
    match state.as_str() {
        "running" | "completed" => j.record(&state, None, None),
        "approval" | "stopped" => {
            j.record(
                if state == "stopped" {
                    "stopped"
                } else {
                    "pending_approval"
                },
                None,
                None,
            )?;
            Err(problem(&state))
        }
        _ => Err(problem("uncertain")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_interactive_read_outlasts_one_contending_window_guard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gemini-window");
        let mut writer = Some(crate::workspace::lock(&path).unwrap());
        let extra = Cell::new(4);
        let reader = wait_for_window(&extra, || {
            let result = crate::daemon::guard(&path);
            // Release the writer just after the first ordinary guard timeout.
            drop(writer.take());
            result
        })
        .unwrap();
        assert_eq!(extra.get(), 3);
        assert_eq!(crate::workspace::lock(&path).unwrap_err().code, "BUSY");
        drop(reader);
        assert!(crate::workspace::lock(&path).is_ok());
    }

    #[test]
    fn caller_and_current_share_a_bound_and_retry_only_window_contention() {
        let extra = Cell::new(4);
        let busy = || Error::new(4, "BUSY", "occupied");
        let mut calls = 0;
        let caller = wait_for_window(&extra, || {
            calls += 1;
            if calls < 4 {
                return Err(busy());
            }
            Ok(tempfile::tempfile().unwrap())
        })
        .unwrap();
        drop(caller);
        assert_eq!(extra.get(), 1);
        let err = wait_for_window(&extra, || {
            calls += 1;
            Err(busy())
        })
        .unwrap_err();
        assert_eq!(calls, 6);
        assert_eq!(extra.get(), 0);
        assert_eq!(err.code, "BUSY");
        assert_eq!(err.data["step"], "window_lock");
        extra.set(4);
        let err = wait_for_window(&extra, || Err(denied())).unwrap_err();
        assert_eq!(err.code, "AGENT_ACCESS_REQUIRED");
        assert_eq!(extra.get(), 4);
    }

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
            host: Host::Gemini(host.clone()),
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
                host: Host::Gemini(sibling),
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
                    assert!(action.is_none());
                    Ok(result.to_owned())
                });
                assert_eq!(status.is_ok(), matches!(result, "running" | "completed"));
                if result == "unknown" {
                    assert_eq!(status.unwrap_err().code, "AGENT_OUTCOME_UNCERTAIN");
                    assert!(log.0.borrow().is_empty());
                }
            }
        }
    }
    #[test]
    fn publishing_a_notice_requires_an_idle_target_and_durable_intent() {
        for previous in ["busy", "unknown", "running", "completed"] {
            let log = Log::default();
            assert!(
                dispatch(&log, false, false, |action| {
                    assert!(action.is_none());
                    Ok(previous.to_owned())
                })
                .is_err()
            );
            assert!(log.0.borrow().is_empty());
        }
        let log = Log::default();
        let err = dispatch(&log, false, false, |action| {
            let Some(allow) = action else {
                return Ok("absent".into());
            };
            allow()?;
            assert_eq!(*log.0.borrow(), ["submitting"]);
            Err(problem("adapter"))
        })
        .unwrap_err();
        assert_eq!(err.code, "AGENT_OUTCOME_UNCERTAIN");
        assert_eq!(*log.0.borrow(), ["submitting"]);
    }

    #[test]
    fn a_replaced_attempt_between_preparation_and_send_cannot_inherit_the_permit() {
        let log = Log::default();
        let err = dispatch(&log, false, false, |grant| {
            let Some(permit) = grant else {
                return Ok("absent".into());
            };
            // This journal reports no eligible original notice after recording.
            confirm(permit, &log, "other-attempt", "changed")?;
            panic!("a replaced attempt cannot send");
        })
        .unwrap_err();
        assert_eq!(err.code, "AGENT_ACCESS_REQUIRED");
        assert_eq!(*log.0.borrow(), ["submitting"]);
    }

    #[test]
    fn slow_history_check_preserves_the_receipt_and_never_calls_send() {
        let log = Log::default();
        // Exercise the same child-process deadline used for a Swift window read.
        let timeout = runtime::output(Command::new("/bin/sleep").arg("10"), 1, 257).unwrap_err();
        assert_eq!(timeout.code, "COMMAND_TIMEOUT");
        let error = dispatch(&log, false, true, |permit| {
            assert!(permit.is_none());
            Err(read_error(&timeout))
        })
        .unwrap_err();
        assert_eq!(error.code, "AGENT_HOST_TIMEOUT");
        assert!(log.0.borrow().is_empty());
        assert_eq!(read_error(&denied()).code, "AGENT_HOST_UNSUPPORTED");
        dispatch(&log, false, true, |permit| {
            assert!(permit.is_none());
            Ok("completed".into())
        })
        .unwrap();
        assert_eq!(*log.0.borrow(), ["completed"]);
    }

    #[test]
    fn disconnected_window_blocks_before_send_and_permits_only_history_afterward() {
        for step in ["draft", "locked", "target", "window", "focus", "busy"] {
            let resumed = Log::default();
            let err = dispatch(&resumed, false, false, |grant| {
                if grant.is_none() {
                    return Ok("absent".into());
                }
                Err(response(step.as_bytes(), "").unwrap_err())
            })
            .unwrap_err();
            assert_eq!(err.code, "AGENT_HOST_PAUSED");
            assert!(resumed.0.borrow().is_empty());

            let err = dispatch(&resumed, false, false, |grant| {
                let Some(permit) = grant else {
                    return Ok("absent".into());
                };
                permit()?;
                Err(problem(step))
            })
            .unwrap_err();
            assert_eq!(err.code, "AGENT_HOST_PAUSED");
            assert_eq!(*resumed.0.borrow(), ["submitting"]);

            dispatch(&resumed, false, true, |permit| {
                assert!(permit.is_none());
                Ok("completed".into())
            })
            .unwrap();
            assert_eq!(*resumed.0.borrow(), ["submitting", "completed"]);
        }
    }

    #[test]
    fn matching_stop_and_approval_have_native_outcomes_without_fabricated_turn_ids() {
        for (state, stage, code) in [
            ("stopped", "stopped", "AGENT_HOST_STOPPED"),
            ("approval", "pending_approval", "AGENT_HOST_APPROVAL"),
        ] {
            let hash = "a".repeat(64);
            let log = Log::default();
            let err = dispatch(&log, true, true, |permit| {
                assert!(permit.is_none());
                response(format!("{hash} {state}").as_bytes(), &hash).map(|v| v.1)
            })
            .unwrap_err();
            assert_eq!(err.code, code);
            assert_eq!(*log.0.borrow(), [stage]);
            let unmatched = Log::default();
            let err = dispatch(&unmatched, false, false, |_| Err(problem(state))).unwrap_err();
            assert_eq!(err.code, code);
            assert!(unmatched.0.borrow().is_empty());
        }
    }

    #[test]
    fn an_adapter_crash_after_the_press_is_reconciled_without_a_second_effect() {
        let log = Log::default();
        let project = tempfile::tempdir().unwrap();
        let err = dispatch(&log, false, false, |grant| {
            let Some(permit) = grant else { return Ok("absent".into()) };
            let mut cmd = Command::new("/bin/sh");
            cmd.env_clear().current_dir(project.path()).args([
                "-c", r#"echo ready; read -r x && test "$x" = press || exit 1; echo effect >> effects; exit 42"#,
            ]);
            let out = worker::send(cmd, permit)?;
            checked(&out, "").map(|v| v.1)
        }).unwrap_err();
        assert_eq!(err.code, "AGENT_OUTCOME_UNCERTAIN");
        for reading in ["absent", "unknown", "completed"] {
            let result = dispatch(&log, false, true, |grant| {
                assert!(grant.is_none());
                Ok(reading.into())
            });
            assert_eq!(result.is_ok(), reading == "completed");
        }
        assert_eq!(*log.0.borrow(), ["submitting", "completed"]);
        assert_eq!(
            std::fs::read(project.path().join("effects")).unwrap(),
            b"effect\n"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires the Apple Swift toolchain, no desktop or AX access"]
    fn swift_window_guards_and_native_receipts() {
        let source = [
            SWIFT,
            include_str!("ax/window_tests.swift"),
            include_str!("gemini/desktop_tests.swift"),
        ]
        .join("\n");
        let result = runtime::output(
            Command::new("/usr/bin/swift")
                .args(["-DRECEIPT_TEST", "-e", &source])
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

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires Apple Swift, stops before desktop access"]
    fn swift_observer_needs_the_parent_before_ax() {
        let mut cmd = Command::new("/usr/bin/swift");
        cmd.args(["-e", SWIFT])
            .env("TH_MODE", "observe")
            .env("TH_PID", "0")
            .env("TH_PARENT_PID", "0");
        let mut called = false;
        let e = worker::observe(cmd, || {
            called = true;
            Err(problem("busy"))
        })
        .unwrap_err();
        assert!(called);
        assert_eq!(e.code, "AGENT_HOST_PAUSED");
    }

    #[test]
    #[ignore = "replays a 15 second cold startup and a two second native read"]
    fn cold_observer_does_not_resubmit_or_lose_its_read_budget() {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(
            r#"
            sleep 15
            echo observe
            read -r ack && test "$ack" = inspect || exit 2
            sleep 2
            echo completed
        "#,
        );
        let log = Log::default();
        let mut test = Some(cmd);
        dispatch(&log, false, true, |grant| {
            assert!(grant.is_none());
            let out = worker::observe(test.take().unwrap(), || Ok(()))?;
            assert!(out.status.success());
            Ok(String::from_utf8(out.stdout).unwrap().trim().into())
        })
        .unwrap();
        assert_eq!(*log.0.borrow(), ["completed"]);
    }

    #[test]
    fn only_bounded_single_line_notifications_reach_the_adapter() {
        for mode in ["send", "inspect", "observe", "current"] {
            assert!(valid_input(mode, "[th] local Question"));
            for invalid in ["", "private message", "[th] first\nsecond", "[th] text\0"] {
                assert!(!valid_input(mode, invalid));
            }
            assert!(!valid_input(mode, &format!("[th] {}", "x".repeat(1024))));
        }
        for mode in ["verify", "caller", "origin"] {
            assert!(valid_input(mode, ""));
            assert!(!valid_input(mode, "[th] local Question"));
        }
        assert!(!valid_input("unknown", ""));
    }

    #[test]
    fn origin_reports_only_a_regular_turn_or_an_exact_local_reference() {
        let id = super::super::store::uuid();
        let hash = "a".repeat(64);
        assert!(
            origin(&format!("ordinary:{}:-:{hash}", &hash[..48])).unwrap()
                == AutopilotOrigin::Direct(super::super::autopilot::Direct {
                    turn: hash[..48].into(),
                    previous: None,
                    body: Some(hash.clone())
                })
        );
        assert!(
            origin(&format!("peer:{id}:{hash}")).unwrap()
                == AutopilotOrigin::Gemini {
                    request: id.clone(),
                    digest: hash.clone()
                }
        );
        for frame in [
            "ordinary",
            "verified",
            "running",
            "busy",
            "peer:",
            "ordinary extra",
            &format!("peer:unknown:{hash}"),
            &format!("peer:{id}:{hash}x"),
        ] {
            assert!(origin(frame).is_err());
        }
        assert!(response(format!("{hash} ordinary").as_bytes(), &hash).is_err());
    }

    #[test]
    fn account_is_pinned_and_raw_output_never_becomes_a_diagnostic() {
        let hash = "a".repeat(64);
        let result = format!("{hash} verified\n");
        assert!(response(result.as_bytes(), &hash).is_ok());
        let oversized = format!("{result}{}", " ".repeat(257 - result.len()));
        assert!(response(oversized.as_bytes(), &hash).is_err());
        assert!(response(result.as_bytes(), &"b".repeat(64)).is_err());
        assert!(response(b"verified", "").is_err());
        assert!(response(format!("{hash} unknown-status").as_bytes(), "").is_err());
        let e = response(b"private-value", "").unwrap_err();
        assert!(!e.data.to_string().contains("private-value"));
    }
}
