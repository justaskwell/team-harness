use serde_json::Value;
use std::{path::Path, process::Command};

fn check(home: &Path, args: &[&str], code: i32) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_th"))
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("GIT_DIR")
        .current_dir(home)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(code), "{args:?} {result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}
#[test]
fn discovery_is_offline_and_covers_the_parser() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let doc = check(home, &["schema"], 0);
    let entries = doc["data"]["operations"].as_array().unwrap();
    assert_eq!(entries.len(), 31);
    let forget = entries
        .iter()
        .find(|v| v["id"] == "workspace.forget")
        .unwrap();
    assert_eq!(forget["authority"], "local");
    assert_ne!(forget["effect"], "inspect");
    assert!(
        forget["arguments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["flag"] == "stale" && a["takes_value"] == true)
    );
    for row in entries {
        let id = row["id"].as_str().unwrap();
        let mut args = vec!["schema"];
        args.extend(id.split('.'));
        assert_eq!(check(home, &args, 0)["data"]["operations"][0], *row);
        assert!(
            row["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["id"] == "json")
        );
    }
    assert_eq!(
        check(home, &["status", "--for", "publish"], 0)["data"]["prerequisites_met"],
        false
    );
    for args in [
        &["schema", "unknown"][..],
        &["status", "--for", "unknown"],
        &["publish", "--all", "AGENTS.md"],
        &["publish", "--confirm", "p", "--dry-run"],
        &["init"],
        &["workspace", "forget"],
        &["workspace", "forget", ".", "--workspace", "."],
    ] {
        check(home, args, 2);
    }
    assert!(home.read_dir().unwrap().next().is_none());
}
#[test]
fn local_workflows_and_distribution() {
    let status = Command::new("python3")
        .args(["-B", "tests/local_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .unwrap();
    assert!(status.success());
}
