use std::process::Command;

#[test]
fn local_schedule_workflows() {
    let status = Command::new("python3")
        .args(["-IB", "tests/schedule_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the isolated local schedule fixture");
    assert!(status.success());
}
