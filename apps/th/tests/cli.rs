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

#[test]
fn rejects_value_arguments_without_echoing_them() {
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["secret", "set", "TOKEN", "synthetic-marker"][..],
        &["secret", "set", "TOKEN=synthetic-marker"],
        &["secret", "set", "--value=synthetic-marker"],
        &["secret", "get", "TOKEN", "--synthetic-marker"],
        &["secret", "synthetic-marker"],
    ] {
        for mode in ["--json", "--non-interactive"] {
            let result = Command::new(env!("CARGO_BIN_EXE_th"))
                .env_clear()
                .env("HOME", home.path())
                .current_dir(home.path())
                .arg(mode)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(2));
            for stream in [&result.stdout, &result.stderr] {
                assert!(!String::from_utf8_lossy(stream).contains("synthetic-marker"));
            }
            if mode == "--json" {
                let reply: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
                assert!(reply["code"].is_string());
                assert_eq!(result.stderr.len(), 0);
            }
        }
    }
    assert!(home.path().read_dir().unwrap().next().is_none());
}

#[test]
fn run_needs_a_separator_and_a_registered_team_before_any_launch() {
    let home = tempfile::tempdir().unwrap();
    for (args, code) in [
        (&["run", "touch", "launched"][..], "INVALID_ARGUMENT"),
        (
            &["run", "--", "touch", "launched", "--json"],
            "WORKSPACE_REQUIRED",
        ),
        (
            &["run", "--dry-run", "--", "touch", "launched"],
            "WORKSPACE_REQUIRED",
        ),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_th"))
            .env_clear()
            .env("HOME", home.path())
            .current_dir(home.path())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        let reply: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(reply["code"], code);
        if code == "WORKSPACE_REQUIRED" {
            assert_eq!(reply["data"]["started"], false);
            assert_eq!(reply["data"]["stage"], "workspace");
        }
    }
    assert!(home.path().read_dir().unwrap().next().is_none());
}
