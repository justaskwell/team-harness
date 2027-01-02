use serde_json::Value;
use std::process::Command;

fn call(args: &[&str]) -> (bool, Value) {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_th"))
        .env_clear()
        .env("HOME", dir.path())
        .env("TH_AUTO_UPDATE", "0")
        .current_dir(dir.path())
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    (
        out.status.success(),
        serde_json::from_slice(&out.stdout).expect("one envelope"),
    )
}
#[test]
fn handoff_is_a_local_explicit_action() {
    let (ok, env) = call(&["schema", "agent.handoff"]);
    assert!(ok, "{env}");
    let s = &env["data"]["operations"][0];
    assert_eq!(s["workspace_required"], false);
    assert_eq!(s["scope"], "os_user");
    assert_eq!(s["quiet"]["supported"], false);
    assert_eq!(s["unattended_forms"].as_array().unwrap().len(), 3);
    assert_eq!(s["terminal_only"][0], "open");
}
#[test]
fn handoff_rejects_ambiguous_or_foreign_targets_before_desktop_access() {
    const ID: &str = "b1568a65-0cff-4682-85d4-db8a8b7904ff";
    for args in [
        vec![ID],
        vec![ID, "--retry", "--verify"],
        vec!["latest", "--open"],
        vec!["../bad", "--open"],
        vec![ID, "--prepare"],
        vec![ID, "--release"],
        vec![ID, "--open", "--verify"],
        vec![ID, "--quiet", "--open"],
        vec![ID, "--team", "other", "--verify"],
        vec![ID, "--workspace", "/", "--prepare", "--profile", "/x"],
        vec![ID, "--open", "--binary", "/bin/true"],
        vec![ID, "--verify"],
    ] {
        let mut command = vec!["agent", "handoff", "claude"];
        command.extend(args);
        assert!(!call(&command).0, "{command:?}");
    }
}

#[test]
fn redirected_open_is_rejected_before_reserving_a_launch() {
    let args = [
        "agent",
        "handoff",
        "claude",
        "b1568a65-0cff-4682-85d4-db8a8b7904ff",
        "--open",
    ];
    let (ok, value) = call(&args);
    assert!(!ok);
    assert_eq!(value["code"], "CLAUDE_HANDOFF_TERMINAL_REQUIRED");
    let dir = tempfile::tempdir().unwrap();
    let p = Command::new(env!("CARGO_BIN_EXE_th"))
        .env_clear()
        .env("HOME", dir.path())
        .env("TH_AUTO_UPDATE", "0")
        .args(args)
        .output()
        .unwrap();
    assert!(!p.status.success());
    assert!(String::from_utf8_lossy(&p.stderr).contains("terminal"));
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[test]
fn retry_is_only_valid_with_open() {
    for mode in ["--verify", "--release", "--prepare"] {
        let (_, value) = call(&[
            "agent",
            "handoff",
            "claude",
            "b1568a65-0cff-4682-85d4-db8a8b7904ff",
            "--profile",
            "/unused",
            "--retry",
            mode,
        ]);
        assert_eq!(value["status"], "invalid_input", "{mode}: {value}");
    }
}

#[test]
fn readiness_does_not_certify_a_foreign_home() {
    let (ok, env) = call(&["status", "--for", "agent.handoff"]);
    assert!(ok);
    assert_eq!(env["data"]["prerequisites_met"], false);
    assert_ne!(env["data"]["next_action"], "agent.find");
}
