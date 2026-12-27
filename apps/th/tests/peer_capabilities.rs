use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn capabilities_are_offline_and_separate_desktop_authority_from_runners() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["claude", "agy", "codex", "swift", "launchctl", "systemctl"] {
        let path = dir.path().join(name);
        fs::write(&path, "#!/bin/sh\necho called >> unexpected\nexit 7\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let call = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_th"))
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .env("HOME", dir.path())
            .env("PATH", dir.path())
            .env("CLAUDECODE", "1")
            .env("CODEX_THREAD_ID", "private-marker")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(!text.contains("private-marker"));
        text
    };
    let read = |args: &[&str]| serde_json::from_str::<Value>(&call(args)).unwrap()["data"].clone();
    let result = read(&["agent", "capabilities", "--json"]);
    assert_eq!(result["runtime"], "not_checked");
    assert_eq!(result["platform"], std::env::consts::OS);
    let modes = result["desktops"].as_array().unwrap();
    assert_eq!(modes.len(), 6);
    for (name, mode) in [
        ("ChatGPT Desktop", "Codex"),
        ("Gemini Desktop", "Project"),
        ("Claude Desktop", "Chat"),
        ("Claude Desktop", "Cowork"),
        ("Claude Desktop", "Code"),
        ("Zed", "Agent Panel"),
    ] {
        let row = modes
            .iter()
            .find(|r| r["desktop"] == name && r["mode"] == mode)
            .unwrap();
        assert!(row["guidance"].is_string());
        if name == "Zed"
            || (name == "Claude Desktop" && mode != "Code")
            || !cfg!(target_os = "macos")
        {
            assert_eq!(row["local"], "unavailable");
            assert_eq!(row["team"], "unavailable");
        } else {
            assert_eq!(row["local"], "experimental");
            assert_eq!(row["team"], "experimental");
        }
    }
    let runners = result["runners"].as_array().unwrap();
    assert_eq!(runners.len(), 3);
    for key in ["codex", "agy", "claude"] {
        let row = runners.iter().find(|r| r["provider"] == key).unwrap();
        assert_eq!(
            row["independent_check"],
            if key == "agy" {
                "blocked"
            } else {
                "separate_approval"
            }
        );
    }
    let human = call(&["agent", "capabilities"]);
    for label in [
        "Claude Desktop",
        "Chat",
        "Cowork",
        "Code",
        "independent-check",
        "th doctor",
    ] {
        assert!(human.contains(label), "{human}");
    }
    assert_eq!(
        read(&["status", "--for", "agent.capabilities", "--json"])["prerequisites_met"],
        true
    );
    let op = read(&["schema", "agent.capabilities", "--json"]);
    assert!(op.to_string().contains("desktops"));
    assert!(!dir.path().join(".th").exists());
    assert!(!dir.path().join("unexpected").exists());
}

#[test]
fn claude_probe_requires_an_explicit_target_and_preserves_offline_inspection() {
    let temp = tempfile::tempdir().unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_th"))
            .env_clear()
            .env("HOME", temp.path())
            .env("PATH", temp.path())
            .env("CLAUDECODE", "1")
            .current_dir(temp.path())
            .args(args)
            .arg("--json")
            .output()
            .unwrap()
    };
    for args in [
        vec!["agent", "probe", "claude"],
        vec!["agent", "probe", "zed"],
        vec!["agent", "probe", "zed", "--channel-stdio"],
        vec![
            "agent",
            "probe",
            "zed",
            "--bundle",
            "/tmp/Zed.app",
            "--conversation",
            "abc",
        ],
        vec![
            "agent",
            "probe",
            "claude",
            "--conversation",
            "private-input",
        ],
        vec![
            "agent",
            "probe",
            "claude",
            "--conversation",
            "00000000-0000-0000-0000-000000000000",
        ],
        vec![
            "agent",
            "probe",
            "claude",
            "--conversation",
            "13c7411d-10fd-4541-9941-5b24eaf5bd2a",
            "--team",
            "example",
        ],
        vec![
            "agent",
            "probe",
            "claude",
            "--conversation",
            "13c7411d-10fd-4541-9941-5b24eaf5bd2a",
            "--workspace",
            ".",
        ],
    ] {
        let output = cli(&args);
        assert_eq!(output.status.code(), Some(2));
        for bytes in [output.stdout, output.stderr] {
            assert!(!String::from_utf8_lossy(&bytes).contains("private-input"));
        }
    }
    let schema = cli(&["schema", "agent.probe"]);
    assert!(schema.status.success());
    let index: Value = serde_json::from_slice(&schema.stdout).unwrap();
    let op = &index["data"]["operations"][0];
    assert_eq!(op["effect"], "inspect");
    assert_eq!(op["workspace_required"], false);
    let ready = cli(&["status", "--for", "agent.probe"]);
    assert!(ready.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&ready.stdout).unwrap()["data"]["prerequisites_met"],
        true
    );
    assert!(temp.path().read_dir().unwrap().next().is_none());
}
