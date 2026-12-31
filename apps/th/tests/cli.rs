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
fn desktop_help_and_schema_agree_on_local_and_team_routes() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_th"))
            .env_clear()
            .env("HOME", home.path())
            .env("TH_AUTO_UPDATE", "0")
            .current_dir(home.path())
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?}: {result:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    let group = run(&["agent", "--help"]);
    let register = run(&["agent", "register", "--help"]);
    assert!(!group.contains("--workspace") && !register.contains("--workspace"));
    assert!(run(&["doctor", "--help"]).contains("--workspace"));
    for expected in ["ChatGPT", "Gemini Desktop", "local", "Codex"] {
        assert!(group.contains(expected) && register.contains(expected));
    }
    for requirement in ["Swift", "Accessibility", "Settings"] {
        assert!(register.contains(requirement));
    }
    let status = run(&["agent", "status", "--help"]);
    assert!(status.contains("authorized") && status.contains("current_input"));
    let data: serde_json::Value = serde_json::from_str(&run(&["schema", "--json"])).unwrap();
    for op in data["data"]["operations"].as_array().unwrap() {
        let id = op["id"].as_str().unwrap();
        if !id.starts_with("agent.") {
            continue;
        }
        if id == "agent.peer-stdio" {
            assert!(op["output"].as_str().unwrap().contains("discovery"));
            assert!(op["summary"].as_str().unwrap().contains("local and team"));
        }
        let scope = op["team_scope"].as_str().unwrap();
        assert!(scope.contains("ChatGPT") && scope.contains("Gemini Desktop"));
        if let Some(team) = op["arguments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "team")
        {
            assert!(team["description"].as_str().unwrap().contains("ChatGPT"));
        }
        if matches!(id, "agent.list" | "agent.find") {
            let args = op["arguments"].as_array().unwrap();
            for arg in ["bound", "desktop", "project", "limit", "cursor"] {
                assert!(args.iter().any(|v| v["id"] == arg), "{id}: {arg}");
            }
            assert_eq!(args.iter().any(|v| v["id"] == "team"), id == "agent.find");
            assert_ne!(op["interaction"], "verified desktop conversation");
        }
        if matches!(
            id,
            "agent.register" | "agent.ask" | "agent.tell" | "agent.reply" | "agent.inbox"
        ) {
            assert!(
                op["interaction"]
                    .as_str()
                    .unwrap()
                    .contains("verified desktop conversation")
            );
        }
    }
    assert!(home.path().read_dir().unwrap().next().is_none());
}

#[test]
fn desktop_identity_cannot_be_selected_by_workspace() {
    let home = tempfile::tempdir().unwrap();
    for args in [
        ["--workspace", ".", "agent", "find"],
        ["agent", "--workspace", ".", "find"],
        ["agent", "find", "--workspace", "."],
        ["agent", "list", "--workspace", "."],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_th"))
            .env_clear()
            .env("HOME", home.path())
            .env("TH_AUTO_UPDATE", "0")
            .current_dir(home.path())
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        let reply: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(reply["code"], "INVALID_TARGET");
    }
    assert!(home.path().read_dir().unwrap().next().is_none());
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

#[test]
fn gemini_identity_failure_does_not_use_an_inherited_codex_thread_or_team() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let probe = home.path().join("codex");
    std::fs::write(&probe, "#!/bin/sh\ntouch called\nexit 1\n").unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o700)).unwrap();
    let thread = "1421b50e-3ea4-4630-b33c-8b36e286dd92";
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_th"))
            .current_dir(home.path())
            .env_clear()
            .env("TH_AUTO_UPDATE", "0")
            .env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
            .env("HOME", home.path())
            .env("CODEX_THREAD_ID", thread)
            .env("ANTIGRAVITY_CONVERSATION_ID", thread)
            .env("ANTIGRAVITY_SOURCE_METADATA", "private tool data")
            .args(["agent", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(!home.path().join("called").exists());
        assert!(!String::from_utf8_lossy(&result.stdout).contains("private tool data"));
        let body: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        body["code"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        run(&["register", "guest", "--charter", "review"]),
        "AGENT_ACCESS_REQUIRED"
    );
    for args in [
        &["register", "guest", "--team", "qa"][..],
        &["find", "--team", "qa"],
        &["tell", "guest", "hello", "--team", "qa"],
        &["ask", "guest", "hello", "--team", "qa"],
    ] {
        assert_eq!(run(args), "AGENT_ACCESS_REQUIRED");
    }
    assert!(!home.path().join(".th/agents/registry.json").exists());
}
