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
    assert_eq!(
        result,
        read(&["agent", "capabilities", "--quiet", "--json"])
    );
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
        assert_eq!(row["quiet_delivery"], false);
        let interaction = match (cfg!(target_os = "macos"), mode) {
            (true, "Codex") => "registered_conversation",
            (true, "Code") => "personal_approval",
            (true, "Project") => "may_affect_foreground",
            _ => "unavailable",
        };
        assert_eq!(row["interaction"], interaction);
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
        "Settings",
        "--quiet",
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

#[test]
fn quiet_mode_refuses_host_access_before_transport_input_or_registration() {
    let home = tempfile::tempdir().unwrap();
    for program in ["codex", "agy", "claude", "swift", "launchctl", "systemctl"] {
        let path = home.path().join(program);
        fs::write(&path, "#!/bin/sh\necho called >> unexpected\nexit 7\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_th"))
            .env_clear()
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env("CODEX_THREAD_ID", "edf25d36-4121-41bd-b72f-d72aad829c51")
            .env("TH_TEST_CODEX_DIR", home.path())
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["agent", "--quiet", "capabilities", "--json"][..],
        &["agent", "list", "--quiet", "--desktop", "gemini", "--json"],
        &["agent", "--quiet", "find", "query", "--json"],
    ] {
        let out = call(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(data["status"], "ok");
    }
    for args in [
        &["--quiet", "list", "--bound"][..],
        &["find", "--quiet", "--bound"],
        &["--quiet", "find", "--team", "private-marker"],
        &[
            "--quiet",
            "register",
            "private-marker",
            "--charter",
            "private-marker",
        ],
        &["unregister", "private-marker", "--quiet"],
        &["--quiet", "autopilot"],
        &["invite", "gemini", "--dry-run", "--quiet"],
        &["--quiet", "ask", "--desktop", "gemini", "private-marker"],
        &["tell", "private-marker", "-", "--quiet"],
        &["--quiet", "inbox"],
        &["--quiet", "reply", "private-marker", "-"],
        &["--quiet", "status", "private-marker"],
        &["--quiet", "recover", "private-marker"],
        &["cancel", "--quiet", "private-marker"],
        &[
            "--quiet",
            "probe",
            "claude",
            "--conversation",
            "private-marker",
        ],
        &["probe", "zed", "--bundle", "private-marker", "--quiet"],
    ] {
        let out = call(&[&["agent", "--json"][..], args].concat());
        assert_eq!(out.status.code(), Some(4), "{args:?}: {out:?}");
        let error: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(error["code"], "AGENT_QUIET_UNAVAILABLE");
        assert_eq!(error["data"]["started"], false);
        assert!(!error.to_string().contains("private-marker"));
        assert_eq!(out.stderr, [] as [u8; 0]);
    }
    let bad = call(&["agent", "--quiet", "autopilot", "private-marker"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("private-marker"));
    for args in [
        &["agent", "--quiet", "peer-stdio"][..],
        &["agent", "probe", "claude", "--channel-stdio", "--quiet"],
    ] {
        let out = call(args);
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        assert_eq!(out.stdout, [] as [u8; 0]);
        assert!(String::from_utf8_lossy(&out.stderr).contains("AGENT_QUIET_UNAVAILABLE"));
    }
    assert!(!home.path().join(".th").exists());
    assert!(!home.path().join("unexpected").exists());
}

#[test]
fn quiet_scope_in_the_report_and_schema_agrees_with_help() {
    let temp = tempfile::tempdir().unwrap();
    let query = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_th"))
            .env_clear()
            .env("HOME", temp.path())
            .current_dir(temp.path())
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?}");
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["data"].clone()
    };
    let help = Command::new(env!("CARGO_BIN_EXE_th"))
        .env_clear()
        .env("HOME", temp.path())
        .current_dir(temp.path())
        .args(["agent", "--help"])
        .output()
        .unwrap();
    let description = String::from_utf8(help.stdout).unwrap();
    assert!(
        help.status.success() && description.contains("--quiet") && description.contains("--bound")
    );
    let report = query(&["agent", "--quiet", "capabilities", "--json"]);
    let scope = &report["quiet"];
    assert_eq!(scope["scope"], "one_command");
    let reads = scope["operations"].as_array().unwrap();
    assert_eq!(reads.len(), 3);
    let schema = query(&["schema", "agent", "--json"]);
    for op in schema["operations"].as_array().unwrap() {
        let args = op["arguments"].as_array().unwrap();
        assert!(
            args.iter()
                .any(|a| a["flag"] == "quiet" && a["takes_value"] == false)
        );
        let allowed = reads.iter().find(|r| r["id"] == op["id"]);
        assert_eq!(op["quiet"]["supported"], allowed.is_some());
        assert_eq!(op["quiet"]["otherwise"], "AGENT_QUIET_UNAVAILABLE");
        if let Some(read) = allowed {
            assert_eq!(
                op["quiet"]["operation_arguments"],
                read["operation_arguments"]
            );
            for field in read["operation_arguments"].as_array().unwrap() {
                assert!(args.iter().any(|a| a["id"] == *field));
                assert!(!matches!(field.as_str(), Some("team" | "bound")));
            }
        }
    }
    assert!(temp.path().read_dir().unwrap().next().is_none());
}

#[test]
fn a_quiet_refusal_does_not_wait_for_private_input_or_open_an_mcp_session() {
    use std::{process::Stdio, time::Duration};
    use wait_timeout::ChildExt as _;
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["--quiet", "peer-stdio"][..],
        &["--quiet", "probe", "claude", "--channel-stdio"],
        &["autopilot", "--quiet"],
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_th"))
            .env_clear()
            .env("HOME", home.path())
            .current_dir(home.path())
            .arg("agent")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        if child
            .wait_timeout(Duration::from_secs(5))
            .unwrap()
            .is_none()
        {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("quiet command waited for input: {args:?}");
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(4));
        assert_eq!(out.stdout, [] as [u8; 0]);
        assert!(String::from_utf8_lossy(&out.stderr).contains("AGENT_QUIET_UNAVAILABLE"));
    }
    assert!(home.path().read_dir().unwrap().next().is_none());
}
