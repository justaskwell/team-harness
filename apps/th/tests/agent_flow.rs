//! The manager override and isolated Codex fixture exist only in debug builds.
#![cfg(debug_assertions)]

#[test]
fn local_agent_exchange_through_the_user_daemon() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/agent_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the isolated agent fixture");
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
