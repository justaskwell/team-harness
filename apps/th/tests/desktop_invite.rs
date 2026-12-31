#![cfg(debug_assertions)]
#[test]
fn verified_invitations_and_scoped_followups() {
    let status = std::process::Command::new("python3")
        .args(["-IB", "tests/agent_invite.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run isolated desktop invitation tests");
    assert!(status.success());
}
