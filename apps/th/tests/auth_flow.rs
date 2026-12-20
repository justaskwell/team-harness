#![cfg(debug_assertions)]

//! The fixture owns a loopback server, isolated homes and a pseudo-terminal.
//! No browser, production credential store or public service is used.
use std::process::Command;

#[test]
fn two_members_and_private_sign_in() {
    let status = Command::new("python3")
        .args(["-B", "tests/auth_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the loopback identity fixture");
    assert!(status.success());
}

#[test]
fn operator_bootstrap() {
    let status = Command::new("python3")
        .args(["-B", "tests/bootstrap_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run operator fixture");
    assert!(status.success());
}
