use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn run(home: &Path, cwd: &Path, args: &[&str], code: i32) -> Value {
    let proc = Command::new(env!("CARGO_BIN_EXE_th"))
        .args(args)
        .arg("--json")
        .current_dir(cwd)
        .env("HOME", home)
        .env("TH_AUTO_UPDATE", "0")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("CODEX_HOME")
        .output()
        .unwrap();
    assert_eq!(proc.status.code(), Some(code), "{args:?} {proc:?}");
    let v: Value = serde_json::from_slice(&proc.stdout).unwrap();
    v["data"].clone()
}

fn data(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn save(path: &Path, v: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(v).unwrap()).unwrap();
}

#[test]
fn initialization_uses_only_the_current_layout_and_preserves_unrelated_files() {
    let base = tempfile::tempdir().unwrap();
    let home = base.path().canonicalize().unwrap();
    let old = home.join(".config/th/config.json");
    save(&old, &json!({"unrelated":true}));
    let root = home.join("work");
    let cmd = |args: &[&str], code| run(&home, &home, args, code);
    let id = cmd(&["init", "work"], 0)["local_id"].clone();
    let original = root.join(".local/team-harness/workspace.json");
    save(&original, &json!({"private":true}));
    assert_eq!(cmd(&["init", "work"], 0)["local_id"], id);
    assert_eq!(
        cmd(&["workspace", "list"], 0)["items"][0]["storage"],
        "current"
    );
    assert_eq!(data(&home.join(".th/config.json")), json!({"teams":{}}));
    assert_eq!(
        data(&home.join(".th/workspaces/index.json"))[id.as_str().unwrap()]["path"],
        json!(root)
    );
    assert_eq!(data(&root.join(".git/th/workspace.json"))["local_id"], id);
    fs::rename(root.join(".git/th"), root.join("saved-state")).unwrap();
    cmd(&["init", "work"], 4);
    assert!(!root.join(".git/th").exists());
    assert_eq!(data(&original), json!({"private":true}));
    assert_eq!(data(&old), json!({"unrelated":true}));
}

#[test]
fn restoring_and_moving_a_checkout_keep_its_identity() {
    let base = tempfile::tempdir().unwrap();
    let home = base.path().canonicalize().unwrap();
    let cmd = |args: &[&str], code| run(&home, &home, args, code);
    let daily = home.join("daily");
    let moved = home.join("moved");
    let other = home.join("other");
    let id = cmd(&["init", "daily"], 0)["local_id"].clone();
    let other_id = cmd(&["init", "other"], 0)["local_id"].clone();
    fs::rename(&daily, &moved).unwrap();
    run(&home, &moved, &["status"], 4);
    assert_eq!(cmd(&["init", "moved"], 0)["local_id"], id);
    let binding = other.join(".git/th/workspace.json");
    let backup = data(&binding);
    save(&binding, &data(&moved.join(".git/th/workspace.json")));
    cmd(&["init", "other"], 4);
    run(&home, &other, &["status"], 4);
    assert!(
        cmd(&["workspace", "list"], 0)["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["storage"] == "blocked" && r["local_id"] == other_id)
    );
    save(&binding, &backup);
    assert_eq!(run(&home, &other, &["status"], 0)["local_id"], other_id);
    fs::write(moved.join(".local"), b"user file").unwrap();
    assert_eq!(run(&home, &moved, &["status"], 0)["local_id"], id);
    assert_eq!(fs::read(moved.join(".local")).unwrap(), b"user file");
}

#[test]
fn missing_operation_lock_does_not_create_a_second_lock_domain() {
    let base = tempfile::tempdir().unwrap();
    let home = base.path().canonicalize().unwrap();
    let root = home.join("daily");
    run(&home, &home, &["init", "daily"], 0);
    let state = root.join(".git/th");
    let lock = state.join("operation.lock");
    fs::remove_file(&lock).unwrap();
    run(&home, &root, &["status"], 0);
    assert!(!lock.exists());
    let reader = fs::File::open(&state).unwrap();
    reader.try_lock().unwrap();
    run(&home, &home, &["init", "daily"], 4);
    assert!(!lock.exists());
    drop(reader);
    run(&home, &home, &["init", "daily"], 0);
    assert!(lock.is_file());
    fs::hard_link(&lock, home.join("unexpected")).unwrap();
    run(&home, &root, &["status"], 4);
    assert!(home.join("unexpected").exists());
}

#[test]
fn inconsistent_identity_records_fail_closed_without_rewriting() {
    let base = tempfile::tempdir().unwrap();
    let home = base.path().canonicalize().unwrap();
    let root = home.join("daily");
    let id = run(&home, &home, &["init", "daily"], 0)["local_id"].clone();
    let config = home.join(".th/config.json");
    let index = home.join(".th/workspaces/index.json");
    let checkout = root.join(".git/th/workspace.json");
    for (path, bad) in [
        (
            config,
            json!({"teams":{"alias":{"connection_id":"missing-account"}}}),
        ),
        (
            index,
            json!({id.as_str().unwrap():{"mode":"team","connection_id":"missing","path":root}}),
        ),
        (
            checkout,
            json!({"format":1,"mode":"personal","local_id":id,"connection_id":false}),
        ),
    ] {
        let original = data(&path);
        save(&path, &bad);
        run(&home, &root, &["status"], 4);
        assert_eq!(data(&path), bad);
        save(&path, &original);
    }
    assert_eq!(run(&home, &root, &["status"], 0)["local_id"], id);
}
