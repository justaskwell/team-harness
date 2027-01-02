#[test]
fn local_job_ownership_and_receipts() {
    assert!(
        std::process::Command::new("python3")
            .args(["-IB", "tests/managed.py", env!("CARGO_BIN_EXE_th")])
            .status()
            .expect("run isolated job lifecycle")
            .success()
    );
}
