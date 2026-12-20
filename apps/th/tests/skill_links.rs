use std::process::Command;

#[test]
fn workspace_skill_installation() {
    let status = Command::new("python3")
        .args(["-IB", "tests/skill_links.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the isolated Skill installation fixture");
    assert!(status.success());
}
