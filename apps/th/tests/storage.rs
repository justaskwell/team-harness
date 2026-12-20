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
fn staged_user_import_then_independent_checkout_migration() {
    let base = tempfile::tempdir().unwrap();
    let home = base.path().canonicalize().unwrap();
    let cmd = |args: &[&str], code| run(&home, &home, args, code);
    let root = home.join("personal");
    let old = home.join(".config/th/config.json");
    let config = home.join(".th/config.json");
    let index = home.join(".th/workspaces/index.json");
    let record = cmd(&["init", "personal"], 0);
    let id = record["local_id"].as_str().unwrap();
    let current = root.join(".git/th");
    let previous = root.join(".local/team-harness");
    fs::create_dir_all(previous.parent().unwrap()).unwrap();
    fs::rename(&current, &previous).unwrap();
    fs::write(previous.join("opaque"), b"keep this").unwrap();
    fs::write(root.join(".local/notes"), b"private").unwrap();
    fs::write(root.join("AGENTS.md"), b"draft").unwrap();
    let offline = home.join("unmounted/team");
    let daily = home.join("daily");
    let auth = home.join(".th/credentials/test.json");
    save(&auth, &json!({"session_token":"synthetic"}));
    let user = json!({"teams":{"team":{"connection_id":"c1","workspaces":{"work":daily,"experiment":offline}}},
        "personal":{id:root},"extra":"kept"});
    save(&old, &user);
    fs::remove_file(&index).unwrap();
    fs::remove_file(&config).unwrap();
    let list = cmd(&["workspace", "list"], 0);
    assert_eq!(list["user_migration_pending"], true);
    assert_eq!(list["total_items"], 3);
    assert_eq!(list["items"][0]["storage"], "migration_pending");
    assert_eq!(run(&home, &root, &["status"], 0)["local_id"], id);
    run(&home, &root, &["diff"], 0);
    run(&home, &root, &["repo", "list"], 0);
    run(&home, &root, &["doctor"], 0);
    assert!(previous.is_dir() && !current.exists() && !config.exists() && !index.exists());
    assert_eq!(data(&old), user);

    // Simulate interruption after committing only the new settings.
    let mut imported = json!({"teams":{"team":{"connection_id":"c1"}},"extra":"kept"});
    save(&config, &imported);
    imported["extra"] = json!("conflict");
    save(&config, &imported);
    cmd(&["init", "personal"], 4);
    assert_eq!(data(&old), user);
    assert_eq!(data(&config), imported);
    assert!(previous.exists() && !index.exists());
    imported["extra"] = json!("kept");
    save(&config, &imported);
    let lock = fs::File::open(previous.join("operation.lock")).unwrap();
    lock.try_lock().unwrap();
    cmd(&["init", "personal"], 4);
    assert!(!old.exists() && previous.exists());
    drop(lock);
    assert_eq!(cmd(&["init", "personal"], 0)["local_id"], id);
    assert!(!previous.exists() && current.is_dir());
    assert_eq!(data(&config), imported);
    let rows = data(&index);
    assert_eq!(rows[id], json!({"mode":"personal","path":root}));
    assert_eq!(
        rows["experiment"],
        json!({"path":offline,"mode":"team","connection_id":"c1"})
    );
    assert_eq!(rows["work"]["path"], json!(daily));
    assert_eq!(data(&auth)["session_token"], "synthetic");
    assert_eq!(fs::read(current.join("opaque")).unwrap(), b"keep this");
    assert_eq!(fs::read(root.join(".local/notes")).unwrap(), b"private");
    fs::remove_dir_all(root.join(".local")).unwrap();
    assert_eq!(run(&home, &root, &["status"], 0)["local_id"], id);
    assert_eq!(fs::read(root.join("AGENTS.md")).unwrap(), b"draft");
    assert!(!root.join(".local").exists());
    let list = cmd(&["workspace", "list"], 0);
    assert_eq!(list["user_migration_pending"], false);
    assert_eq!(list["items"][0]["storage"], "current");
    assert_eq!(list["items"][1]["storage"], "unavailable");
}

#[test]
fn divergent_checkout_records_and_unsafe_links_preserve_both_sides() {
    let base = tempfile::tempdir().unwrap();
    let home = base.path().canonicalize().unwrap();
    let cmd = |args: &[&str], code| run(&home, &home, args, code);
    cmd(&["init", "work"], 0);
    let previous = home.join("work/.local/team-harness");
    let current = home.join("work/.git/th");
    let b = data(&current.join("workspace.json"));
    save(&previous.join("workspace.json"), &b);
    fs::write(previous.join("branch"), "stale").unwrap();
    cmd(&["init", "work"], 4);
    assert_eq!(data(&current.join("workspace.json")), b);
    assert_eq!(fs::read(previous.join("branch")).unwrap(), b"stale");
    fs::remove_dir_all(&current).unwrap();
    let draft = home.join("draft");
    fs::write(&draft, "keep").unwrap();
    std::os::unix::fs::symlink(&draft, previous.join("p_link.json")).unwrap();
    cmd(&["init", "work"], 4);
    assert!(!current.exists());
    assert_eq!(fs::read(&draft).unwrap(), b"keep");
    fs::remove_file(previous.join("p_link.json")).unwrap();
    save(
        &previous.join("target.json"),
        &json!({"format":1,"binding":{"local_id":"different"}}),
    );
    cmd(&["init", "work"], 4);
    assert!(previous.join("target.json").exists() && !current.exists());
}

#[test]
fn migration_rejects_symlinks_and_retains_a_resumable_registry() {
    let base = tempfile::tempdir().unwrap();
    let home = base.path().canonicalize().unwrap();
    let cmd = |args: &[&str], code| run(&home, &home, args, code);
    let old = home.join(".config/th/config.json");
    let index = home.join(".th/workspaces/index.json");
    let config = home.join(".th/config.json");
    let outside = home.join("unrelated.json");
    let original = json!({"teams": {}, "personal": {"offline":home.join("other")}});
    save(&outside, &original);
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &old).unwrap();
    cmd(&["workspace", "list"], 4);
    cmd(&["init", "daily"], 4);
    assert_eq!(data(&outside), original);
    assert!(!home.join("daily").exists());
    assert!(!index.exists() && !config.exists());
    fs::remove_file(&old).unwrap();
    save(&old, &original);
    fs::create_dir_all(index.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &index).unwrap();
    cmd(&["init", "daily"], 4);
    assert_eq!(data(&old), original);
    assert_eq!(data(&outside), original);
    fs::remove_file(&index).unwrap();
    let staged = json!({"offline":{"path":home.join("other"),"mode":"personal"}});
    save(&index, &staged);
    save(&config, &json!({"teams":{}}));
    assert_eq!(
        cmd(&["workspace", "list"], 0)["user_migration_pending"],
        true
    );
    let lock = fs::File::create(old.with_file_name("registry.lock")).unwrap();
    lock.try_lock().unwrap();
    cmd(&["init", "daily"], 4);
    assert!(old.exists() && !home.join("daily").exists());
    assert_eq!(data(&index), staged);
    drop(lock);
    cmd(&["init", "daily"], 0);
    assert!(!old.exists());
    assert_eq!(data(&index)["offline"], staged["offline"]);
    assert_eq!(data(&outside), original);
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
