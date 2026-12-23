use std::process::Command;

#[test]
fn local_schedule_workflows() {
    let status = Command::new("python3")
        .args(["-IB", "tests/schedule_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the isolated local schedule fixture");
    assert!(status.success());
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "waits for the daemon's periodic rescan with a fake user manager"]
fn schedule_reconciles_a_lost_notification() {
    let status = Command::new("python3")
        .args([
            "-IB",
            "tests/schedule_fixture.py",
            env!("CARGO_BIN_EXE_th"),
            "--rescan",
        ])
        .status()
        .expect("run the supervised scheduler fixture");
    assert!(status.success());
}
