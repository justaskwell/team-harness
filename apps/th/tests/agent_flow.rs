//! The manager override and isolated Codex fixture exist only in debug builds.
#![cfg(debug_assertions)]

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a qualified Codex CLI and its macOS sandbox"]
fn nested_host_permissions() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/agent_sandbox.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the isolated Codex sandbox fixture");
    assert!(status.success());
}

#[test]
fn local_agent_exchange_through_the_user_daemon() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/agent_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the isolated agent fixture");
    assert!(status.success());
}

#[test]
fn local_delivery_order_and_revocation() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/agent_orders.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run isolated local delivery and withdrawal checks");
    assert!(status.success());
}

#[test]
fn worker_parent_admission() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/agent_admission.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run isolated worker admission checks");
    assert!(status.success());
}

#[test]
fn team_recovery_and_isolation() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/agent_resilience.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run isolated mailbox recovery checks");
    assert!(status.success());
}

#[test]
fn local_desktop_deferral_and_expired_reply() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/agent_desktop.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run isolated desktop admission checks");
    assert!(status.success());
}
