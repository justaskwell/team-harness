//! Controlled desktop identities only. Never use the installed daemon.
#![cfg(debug_assertions)]
#[test]
fn local_autopilot() {
    let result = std::process::Command::new("python3")
        .args(["-IB", "tests/autopilot.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn incoming_autopilot_replies_stay_in_the_verified_run_and_turn() {
    let result = std::process::Command::new("python3")
        .args(["-IB", "tests/autopilot_origin.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn local_decisions_resume_only_from_the_owner() {
    let result = std::process::Command::new("python3")
        .args(["-IB", "tests/autopilot_answer.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .unwrap();
    assert!(result.success());
}
