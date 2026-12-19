#![cfg(debug_assertions)]

//! The test runs real Git smart HTTP and isolated th workspaces without
//! touching developer credentials or the production service.
use std::process::Command;

#[test]
fn publish_adopt_and_resume() {
    let status = Command::new("python3")
        .args(["-B", "tests/git_workflows.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the loopback Git fixture");
    assert!(status.success());
}
