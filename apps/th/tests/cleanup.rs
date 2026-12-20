use std::process::Command;

#[test]
fn guarded_housekeeping() {
    if std::env::var_os("TH_FIXTURE_HOLD").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    let status = Command::new("python3")
        .args(["-IB", "tests/cleanup_fixture.py", env!("CARGO_BIN_EXE_th")])
        .arg(std::env::current_exe().unwrap())
        .status()
        .expect("run the isolated housekeeping fixture");
    assert!(status.success());
}
