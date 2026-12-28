use super::super::{
    Attempt,
    team_tests::{hosts, pair},
    uuid,
};
use super::*;
use serde_json::{Value, json};

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("agents");
    for item in ["", "locks", "requests", "access", "backoff", "resolved"] {
        workspace::directory(&root.join(item), true).unwrap();
    }
    workspace::write(&root.join("locks/registry"), b"").unwrap();
    let reg = json!({"format":1,"device":uuid(),"retired":[uuid()],"peers":[],"removals":[]});
    workspace::write(
        &root.join("registry.json"),
        &serde_json::to_vec(&reg).unwrap(),
    )
    .unwrap();
    (home, root)
}

fn address(v: &mut Value) {
    let host = v.as_object_mut().unwrap().remove("host").unwrap();
    if host != "codex" {
        v["gemini"] = host["gemini"].clone();
    }
}

fn previous(reg: &Registry, r: &Record) -> (Value, Value) {
    let mut one = serde_json::to_value(reg).unwrap();
    let mut two = serde_json::to_value(r).unwrap();
    one["format"] = json!(1);
    two["format"] = json!(1);
    for peer in one["peers"].as_array_mut().unwrap() {
        address(&mut peer["binding"]);
    }
    for side in ["sender", "recipient"] {
        if !two[side].is_null() {
            address(&mut two[side]);
        }
    }
    (one, two)
}

#[test]
fn converts_routes_aliases_original_bindings_and_stopped_attempts_exactly_once() {
    let [codex, gemini, _] = hosts();
    for (mut reg, mut r) in pair(&codex, &codex, true) {
        let (home, base) = fixture();
        let account = "b".repeat(64);
        reg.peers[0].binding.account.clone_from(&account);
        for b in [&mut r.sender, &mut r.recipient].into_iter().flatten() {
            b.account.clone_from(&account);
        }
        let mut other = reg.peers[0].clone();
        other.profile.peer_id = uuid();
        other.profile.name = "other".into();
        other.binding.host = serde_json::from_value(gemini.clone()).unwrap();
        other.binding.thread = uuid();
        other.teams.clear();
        reg.peers.push(other);
        reg.retired.insert(uuid());
        let mut attempt = Attempt::new();
        attempt.stage = "stopped".into();
        attempt.submitted = true;
        attempt.error = Some("AGENT_HOST_STOPPED".into());
        r.question = Some(attempt);
        r.committed_receipt = Some("synthetic receipt".into());
        let (old_reg, old_record) = previous(&reg, &r);
        let reg_bytes = serde_json::to_vec(&old_reg).unwrap();
        let msg_bytes = serde_json::to_vec(&old_record).unwrap();
        let route = format!("requests/{}.json", r.id());
        workspace::write(&base.join("registry.json"), &reg_bytes).unwrap();
        workspace::write(&base.join(&route), &msg_bytes).unwrap();
        let changed = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(321_456_789);
        File::open(base.join(&route))
            .unwrap()
            .set_modified(changed)
            .unwrap();
        let markers = [
            ("access/suspended", b"held".as_slice()),
            ("backoff/due", b"2000000000"),
            ("resolved/withdrawn", b"true"),
        ];
        for (path, bytes) in markers {
            workspace::write(&base.join(path), bytes).unwrap();
        }
        let original = base.metadata().unwrap().ino();
        migrate(&base).unwrap();
        let saved = fs::read_dir(home.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p != &base)
            .unwrap();
        assert_eq!(saved.metadata().unwrap().ino(), original);
        assert_eq!(fs::read(saved.join("registry.json")).unwrap(), reg_bytes);
        assert_eq!(fs::read(saved.join(&route)).unwrap(), msg_bytes);
        let reread: Registry = read(&base.join("registry.json")).unwrap().unwrap();
        let receipt: Record = read(&base.join(&route)).unwrap().unwrap();
        assert!(reread == reg && receipt == r);
        assert_eq!(
            base.join(&route).metadata().unwrap().modified().unwrap(),
            changed
        );
        for (path, bytes) in markers {
            for folder in [&saved, &base] {
                assert_eq!(fs::read(folder.join(path)).unwrap(), bytes);
            }
        }
        let active = inventory(&base).unwrap();
        migrate(&base).unwrap();
        assert!(active == inventory(&base).unwrap());
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 2);
    }
}

#[test]
fn invalid_old_addresses_cannot_acquire_a_host_or_a_new_team_grant() {
    let [codex, gemini, _] = hosts();
    let [(mut reg, mut r), _] = pair(&gemini, &codex, false);
    reg.peers[0].binding.account = "a".repeat(64);
    r.sender = Some(reg.peers[0].binding.clone());
    let (mut old, mut msg) = previous(&reg, &r);
    let encode = |v: &Value| serde_json::to_vec(v).unwrap();
    assert!(registry(&encode(&old)).is_err());
    assert!(request(r.id(), &encode(&msg)).is_err());
    old["peers"][0]["teams"] = json!([]);
    msg["route"] = Value::Null;
    assert!(registry(&encode(&old)).is_ok());
    assert!(request(r.id(), &encode(&msg)).is_ok());
    assert!(request(&uuid(), &encode(&msg)).is_err());
    for (key, value) in [
        ("gemini", Value::Null),
        ("gemini", json!({"pid":42})),
        ("host", codex),
        ("account", json!("unverified")),
        ("cwd", json!("/outside")),
        ("thread", json!("invalid")),
        ("untrusted", json!(true)),
    ] {
        let mut bad = old.clone();
        bad["peers"][0]["binding"][key] = value;
        assert!(registry(&encode(&bad)).is_err(), "{key}");
    }
    let duplicate =
        old.to_string()
            .replacen("\"thread\":", "\"thread\":\"ambiguous\",\"thread\":", 1);
    assert!(registry(duplicate.as_bytes()).is_err());
    assert!(serde_json::from_value::<Registry>(old).is_err());
    assert!(serde_json::from_value::<Record>(msg).is_err());
}

#[test]
fn busy_or_unsafe_sources_leave_the_original_directory_in_place() {
    let (home, base) = fixture();
    let reg = base.join("registry.json");
    let original = fs::read(&reg).unwrap();
    let unchanged = || {
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 1);
        assert_eq!(fs::read(&reg).unwrap(), original);
    };
    for name in [
        "registry",
        "retry-deadline",
        "attempt-active",
        "other-request",
    ] {
        let guard = workspace::lock(&base.join("locks").join(name)).unwrap();
        assert_eq!(migrate(&base).unwrap_err().code, "BUSY");
        unchanged();
        guard.unlock().unwrap();
    }
    let file = base.join("requests").join(format!("{}.json", uuid()));
    std::os::unix::fs::symlink(&reg, &file).unwrap();
    assert!(migrate(&base).is_err());
    unchanged();
    fs::remove_file(&file).unwrap();
    fs::hard_link(&reg, &file).unwrap();
    assert!(migrate(&base).is_err());
    unchanged();
    fs::remove_file(&file).unwrap();
    workspace::write(&file, b"{").unwrap();
    assert!(migrate(&base).is_err());
    unchanged();
    assert_eq!(fs::read(&file).unwrap(), b"{");
    fs::remove_file(&reg).unwrap();
    assert!(migrate(&base).is_err());
    assert!(!reg.exists());
}

#[test]
fn duplicate_retirements_or_missing_evidence_must_not_be_silently_normalized() {
    let codex = &hosts()[0];
    let [(mut reg, mut row), _] = pair(codex, codex, false);
    reg.peers[0].binding.account = "a".repeat(64);
    row.sender = Some(reg.peers[0].binding.clone());
    let (mut old, mut msg) = previous(&reg, &row);
    let id = uuid();
    old["retired"] = json!([id, id]);
    assert!(registry(&serde_json::to_vec(&old).unwrap()).is_err());
    msg.as_object_mut().unwrap().remove("answer");
    assert!(request(row.id(), &serde_json::to_vec(&msg).unwrap()).is_err());
}
