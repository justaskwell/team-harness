//! Neither fixture contacts the actual login manager.
#![cfg(debug_assertions)]

fn lifecycle(mode: &str) {
    let status = std::process::Command::new("python3")
        .args([
            "-IB",
            "tests/daemon_fixture.py",
            env!("CARGO_BIN_EXE_th"),
            mode,
        ])
        .status()
        .expect("run the disposable manager fixture");
    assert!(status.success());
}

#[test]
fn control_socket_path_boundary() {
    lifecycle("socket");
}

#[test]
fn agent_upgrade_blocks_only_messaging_and_resumes_after_an_idle_restart() {
    lifecycle("migration");
}

#[test]
fn user_service_lifecycle() {
    lifecycle("lifecycle");
}

#[test]
#[ignore = "waits for a real minute boundary"]
fn automatic_dispatch() {
    lifecycle("minute");
}

#[test]
#[ignore = "measures the actual per-route read intervals on loopback"]
fn shared_mailbox_read_intervals() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/polling_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the scripted mailbox");
    assert!(status.success());
}

#[test]
#[ignore = "measures transport retry and shared service deadlines across daemon restart"]
fn mailbox_reconnection_preserves_rate_limits() {
    let status = std::process::Command::new("python3")
        .args([
            "-IB",
            "tests/reconnect_fixture.py",
            env!("CARGO_BIN_EXE_th"),
        ])
        .status()
        .expect("run the isolated reconnect fixture");
    assert!(status.success());
}

#[test]
#[ignore = "waits for a scheduled minute while a separate team route is stalled"]
fn independent_teams_and_scheduled_delivery() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/team_isolation.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the isolated team and schedule fixture");
    assert!(status.success());
}
