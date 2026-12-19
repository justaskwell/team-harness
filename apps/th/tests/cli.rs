use std::process::Command;

#[test]
fn reports_version_and_help() {
    for (flag, expected) in [
        ("--version", concat!("th ", env!("CARGO_PKG_VERSION"))),
        ("--help", env!("CARGO_PKG_DESCRIPTION")),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_th"))
            .arg(flag)
            .output()
            .unwrap();
        assert!(result.status.success());
        assert!(String::from_utf8_lossy(&result.stdout).contains(expected));
    }
}

#[test]
fn rejects_unknown_commands() {
    let result = Command::new(env!("CARGO_BIN_EXE_th"))
        .arg("unknown-command")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("unknown-command"));
}
