//! Offline public contract. Never use the operator's account or daemon.
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};
fn call(args: &[&str], input: &Value) -> Value {
    let home = tempfile::tempdir().unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_th"))
        .env_clear()
        .env("HOME", home.path())
        .env("TH_AUTO_UPDATE", "0")
        .current_dir(home.path())
        .args(args)
        .arg("--json")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !input.is_null() {
        c.stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
    }
    let o = c.wait_with_output().unwrap();
    assert!(home.path().read_dir().unwrap().next().is_none());
    assert_eq!(o.stderr, [] as [u8; 0]);
    assert!(!String::from_utf8_lossy(&o.stdout).contains("private-canary"));
    serde_json::from_slice(&o.stdout).unwrap()
}
#[test]
fn discovery_separates_live_control_and_transfer() {
    let data = call(&["job", "routes"], &Value::Null);
    let rc = data["data"]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["provider"] == "claude")
        .unwrap();
    let caps = &rc["capabilities"];
    assert_eq!(caps["live_takeover"], false);
    assert_eq!(caps["steer"], false);
    if cfg!(target_os = "macos") {
        assert_eq!(caps["route"], "experimental");
        assert_eq!(caps["execution"], "remote_control");
        assert_eq!(caps["desktop_activation"], false);
        assert_eq!(caps["resumable_pause"], false);
    } else {
        assert_eq!(caps["route"], "blocked");
    }
}
#[test]
fn start_accepts_only_the_existing_job_id() {
    let id = "37749961-3f84-4fc7-9201-e9a94de660a7";
    for args in [
        &["job", "start"][..],
        &["job", "start", "private-canary"],
        &["job", "start", id, "private-canary"],
        &["job", "start", id, "--turn", "1"],
        &["job", "start", id, "--request-id", id],
        &["job", "start", id, "--confirm", id],
    ] {
        assert_eq!(call(args, &Value::Null)["code"], "INVALID_ARGUMENT");
    }
    assert_eq!(
        call(&["job", "start", id], &Value::Null)["code"],
        "WORKSPACE_REQUIRED"
    );
}
#[test]
fn control_needs_an_exact_job_and_turn() {
    let id = "37749961-3f84-4fc7-9201-e9a94de660a7";
    for args in [
        &["job", "stop", id][..],
        &["job", "correct", id],
        &["job", "correct", id, "--turn", "1"],
        &["job", "stop", id, "--turn", "0"],
        &["job", "stop", "bad", "--turn", "1"],
        &["job", "stop", id, "--turn", "9"],
        &["job", "stop", id, "--turn", "1", "--request-id", id],
        &[
            "job",
            "correct",
            id,
            "--turn",
            "1",
            "--request-id",
            "private-canary",
        ],
        &[
            "job",
            "correct",
            id,
            "--turn",
            "1",
            "--request-id",
            id,
            "private-canary",
        ],
    ] {
        assert_eq!(call(args, &Value::Null)["code"], "INVALID_ARGUMENT");
    }
    for args in [
        &["job", "stop", id, "--turn", "8"][..],
        &["job", "correct", id, "--turn", "1", "--request-id", id],
    ] {
        assert_eq!(
            call(args, &json!({"text":"private-canary"}))["code"],
            "WORKSPACE_REQUIRED"
        );
    }
}
#[test]
fn controls_require_local_authority_and_disclose_their_effects() {
    for op in ["job.start", "job.stop", "job.correct"] {
        let v = call(&["schema", op], &Value::Null);
        let s = &v["data"]["operations"][0];
        assert_eq!(s["workspace_required"], true);
        assert_eq!(s["authority"], "local");
        assert_eq!(s["action_kind"], "direct");
        assert_ne!(s["effect"], "inspect");
        let flags = &s["unattended_forms"][0]["required"];
        let result = &s["output_schema"]["variants"][0]["fields"];
        assert_eq!(result["job_id"]["required"], true);
        assert_eq!(result["remote_control"]["required"], false);
        assert_eq!(result["remote_control"]["type"], "object");
        if op == "job.start" {
            assert_eq!(flags, &json!(["job_id"]));
            assert!(s.get("stdin").is_none());
            assert_eq!(s["hard_spend_cap"], false);
            assert!(
                s["interaction"]
                    .as_str()
                    .unwrap()
                    .contains("wait_for_start")
            );
        } else if op == "job.correct" {
            assert_eq!(flags, &json!(["job_id", "turn", "request-id", "stdin"]));
            assert_eq!(s["stdin"]["required"], true);
            assert_eq!(s["stdin"]["schema"]["required"], json!(["text"]));
            assert_eq!(s["stdin"]["schema"]["additionalProperties"], false);
            assert_eq!(s["hard_spend_cap"], false);
        } else {
            assert_eq!(flags, &json!(["job_id", "turn"]));
            assert!(s.get("stdin").is_none());
        }
    }
}
#[test]
fn submit_has_explicit_consent_and_bounded_history() {
    let data = call(&["schema", "job.submit"], &json!(null));
    let schema = &data["data"]["operations"][0]["stdin"]["schema"];
    assert_eq!(
        schema["else"]["properties"]["provider"]["not"]["const"],
        "claude"
    );
    let rc = &schema["properties"]["remote_control"];
    assert_eq!(rc["additionalProperties"], false);
    assert_eq!(rc["required"], json!(["sync", "project", "max_turns"]));
    assert_eq!(rc["properties"]["sync"]["const"], true);
    assert_eq!(rc["properties"]["project"]["pattern"], "^/");
    assert_eq!(rc["properties"]["max_turns"]["minimum"], 1);
    assert_eq!(rc["properties"]["max_turns"]["maximum"], 8);
    let wait = &rc["properties"]["wait_for_start"];
    assert_eq!(wait["type"], "boolean");
    assert_eq!(wait["default"], false);
    assert!(
        wait["description"]
            .as_str()
            .unwrap()
            .contains("th job start")
    );
    assert_eq!(schema["if"]["required"], json!(["remote_control"]));
    let active = &schema["then"];
    assert_eq!(active["properties"]["provider"]["const"], "claude");
    assert_eq!(active["required"], json!(["history"]));
    assert_eq!(active["properties"]["history"]["const"], "native");
    assert_eq!(active["not"]["required"], json!(["reader_revision"]));
}
