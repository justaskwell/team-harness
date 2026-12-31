//! Offline inventory from outside the registered projects. No desktop is needed.
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

fn id() -> String {
    Uuid::new_v4().to_string()
}

fn cli(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_th"));
    cmd.env_clear()
        .env("HOME", home)
        .env("PATH", home)
        .current_dir(home)
        .arg("agent");
    cmd
}

fn read(home: &Path, args: &[&str]) -> Value {
    let out = cli(home).args(args).arg("--json").output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    assert_eq!(out.stderr.len(), 0);
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
}

fn reject(home: &Path, args: &[&str], code: &str) {
    let out = cli(home).args(args).arg("--json").output().unwrap();
    assert!(!out.status.success(), "{args:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["code"],
        code
    );
}

fn registry(home: &Path) -> PathBuf {
    let agents = home.join(".th/agents");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&agents)
        .unwrap();
    let device = id();
    let peer = |name: &str, project: &str, host: Value| {
        let path = format!("/private-checkout/{project}");
        json!({
            "profile":{"name":name,"charter":"Check changes","project":project,
                       "account_id":"local","device_id":device,"peer_id":id(),"revision":id()},
            "binding":{"account":"private-account","thread":id(),"host":host,
                       "project":path,"cwd":path},
            "doing":null,"updated":123,"teams":[]
        })
    };
    let mut author = peer("author", "catalog", json!("codex"));
    author["doing"] = json!("Checking invoices");
    author["teams"] = json!([{
        "route":{"connection":id(),"account":"private-team","device":device,
                 "workspace":id(),"server":"https://example.invalid","application":id(),"space":"qa"},
        "profile":{"name":"hidden","charter":"Team only","project":"other",
                   "account_id":"private-team","device_id":device,"peer_id":id(),"revision":id()},
        "published":true,"verified":id()
    }]);
    let reviewer = peer(
        "review",
        "catalog",
        json!({"gemini":{
            "project":id(),"pid":100,"helper":101,"trajectory":vec![1;32]
        }}),
    );
    let tester = peer(
        "testing",
        "catalog-api",
        json!({"claude":{
            "desktop":110,"code":111,"mcp":112,"host_session":"private-session",
            "proc_start":"start","processes":vec![2;32],"socket_dev":1,"socket_ino":2
        }}),
    );
    let store = json!({"format":2,"device":device,"peers":[author,reviewer,tester],
                       "retired":["retired-name"],"removals":[]});
    let path = agents.join("registry.json");
    fs::write(&path, store.to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    path
}

#[test]
fn local_reads_need_no_registration_daemon_or_host_and_grant_no_access() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let empty = json!({"items":[],"total_items":0,"next_cursor":null});
    assert_eq!(read(root, &["list"]), empty);
    assert_eq!(read(root, &["find"]), empty);
    assert!(root.read_dir().unwrap().next().is_none());

    let path = registry(root);
    let before = fs::read(&path).unwrap();
    let original = serde_json::from_slice::<Value>(&before).unwrap();
    let data = read(root, &["list"]);
    assert_eq!(read(root, &["find"]), data);
    assert_eq!(data["total_items"], 3);
    for (peer, desktop) in original["peers"]
        .as_array()
        .unwrap()
        .iter()
        .zip(["chatgpt", "gemini", "claude"])
    {
        let p = &peer["profile"];
        let expected = json!({
            "name":p["name"],"peer_id":p["peer_id"],"revision":p["revision"],
            "desktop":desktop,"project":p["project"],"charter":p["charter"],
            "doing":peer["doing"],"registration_updated_at":123,
            "last_activity_at":null,"title":null,"host_status":"unknown"
        });
        assert_eq!(
            read(root, &["list", "--desktop", desktop])["items"],
            json!([expected])
        );
        assert!(data["items"].as_array().unwrap().contains(&expected));
        assert_eq!(
            read(root, &["find", peer["binding"]["thread"].as_str().unwrap()]),
            empty
        );
    }
    for private in [
        "hidden",
        "private-account",
        "private-checkout",
        "private-session",
        "retired-name",
    ] {
        assert_eq!(read(root, &["find", private]), empty);
    }
    let out = cli(root).arg("list").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success() && !text.contains("private-"));
    for label in [
        "author",
        "chatgpt",
        "gemini",
        "claude",
        "catalog-api",
        "Check changes",
        "Checking invoices",
    ] {
        assert!(text.contains(label), "{text}");
    }
    for name in ["claude", "agy", "codex", "swift", "launchctl", "systemctl"] {
        let trap = root.join(name);
        fs::write(&trap, "#!/bin/sh\necho called >> unexpected\nexit 7\n").unwrap();
        fs::set_permissions(trap, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for key in [
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_THREAD_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
    ] {
        let out = cli(root)
            .env(key, id())
            .args(["find", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{key}: {out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"],
            data
        );
    }
    for args in [
        &["list", "--bound"][..],
        &["find", "--bound"],
        &["find", "--team", "qa"],
        &["ask", "author", "Unauthorized"],
        &["tell", "author", "Unauthorized"],
    ] {
        reject(root, args, "AGENT_ACCESS_REQUIRED");
    }
    assert!(!root.join("unexpected").exists());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o400);
    assert_eq!(root.join(".th").read_dir().unwrap().count(), 1);
    assert_eq!(root.join(".th/agents").read_dir().unwrap().count(), 1);
}

#[test]
fn filters_precede_pagination_and_a_changed_query_or_registry_expires_the_cursor() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let path = registry(root);
    let all = read(root, &["find", "CATALOG"]);
    assert_eq!(all["total_items"], 3);
    assert_eq!(read(root, &["find", "INVOICES author"])["total_items"], 1);
    assert_eq!(
        read(root, &["find", "review", "--desktop", "claude"])["total_items"],
        0
    );
    let options = ["find", "CHECK", "--project", "catalog"];
    let filtered = read(root, &options);
    assert_eq!(filtered["total_items"], 2);
    assert_eq!(read(root, &["list", "--project", "catalog"]), filtered);
    let first = read(root, &[&options[..], &["--limit", "1"]].concat());
    assert_eq!(first["total_items"], 2);
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = [&options[..], &["--cursor", cursor]].concat();
    let last = read(root, &next);
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert!(last["next_cursor"].is_null());
    assert_eq!(
        filtered["items"],
        json!([first["items"][0], last["items"][0]])
    );
    reject(
        root,
        &["find", "--project", "catalog", "--cursor", cursor],
        "CURSOR_EXPIRED",
    );
    reject(root, &["list", "--limit", "0"], "INVALID_LIMIT");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["peers"].as_array_mut().unwrap().remove(0);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(path, state.to_string()).unwrap();
    reject(root, &next, "CURSOR_EXPIRED");
    assert_eq!(read(root, &["list"])["total_items"], 2);
}

#[test]
fn a_directory_cannot_follow_another_profiles_registry_or_read_public_state() {
    let owner = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let path = registry(owner.path());
    let agents = other.path().join(".th/agents");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&agents)
        .unwrap();
    symlink(&path, agents.join("registry.json")).unwrap();
    reject(other.path(), &["list"], "UNSAFE_STATE");
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    reject(owner.path(), &["find"], "AGENT_RECORD_INVALID");
}
