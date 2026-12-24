//! Exercise the HTTP handler with the same compare-and-set semantics as Workspace KV.
#![expect(
    clippy::manual_assert_eq,
    reason = "Keep keys and values out of assertion failures."
)]
use super::*;
use crate::secrets::{Record, Store};
use cell_sdk::resources;
use std::{future::ready, sync::Mutex};

#[derive(Default)]
pub(super) struct Memory {
    row: Mutex<Option<resources::Entry<Record>>>,
}

impl Store for Memory {
    fn load(&self) -> impl Future<Output = Result<Option<resources::Entry<Record>>>> {
        ready(Ok(self.row.lock().unwrap().clone()))
    }

    fn save(&self, version: Option<&str>, next: &Record) -> impl Future<Output = Result<()>> {
        let mut row = self.row.lock().unwrap();
        if row.as_ref().map(|entry| entry.version.as_str()) != version {
            return ready(Err(crate::secrets::CONFLICT));
        }
        *row = Some(resources::Entry {
            version: th_secrets::new_id().unwrap(),
            value: next.clone(),
            expires_at: None,
        });
        ready(Ok(()))
    }
}

pub(super) fn call_store(
    store: &impl Store,
    headers: Headers,
    path: &str,
    change: Option<&Value>,
) -> (u16, Value) {
    let method = if change.is_some() {
        Method::Post
    } else {
        Method::Get
    };
    let body = change.map_or_else(Vec::new, |v| serde_json::to_vec(v).unwrap());
    let req = Request::new(method, path, None, None, headers, body);
    let response = block_on(route_with_store(req, setting, Offline, store)).unwrap_or_else(error);
    (
        response.status(),
        serde_json::from_slice(response.body()).unwrap(),
    )
}

fn get(store: &impl Store, role: &str) -> Value {
    let (status, data) = call_store(store, member(role), "/v1/secrets", None);
    assert_eq!(status, 200);
    data
}

fn post(store: &impl Store, body: &Value, status: u16) -> Value {
    let result = call_store(store, member("editor"), "/v1/secrets", Some(body));
    assert_eq!(result.0, status);
    result.1
}

fn set(rev: &str, id: &str, value: &str) -> Value {
    json!({
        "operation_id":id,
        "expected_revision":rev,
        "action":"set",
        "name":"PRIVATE_NAME",
        "value":value,
    })
}

fn open(body: &Value) -> th_secrets::Entries {
    th_secrets::open(
        "team",
        body["revision"].as_str().unwrap(),
        body["snapshot"].as_str().unwrap(),
        body["key"].as_str().unwrap(),
    )
    .unwrap()
}

#[test]
fn credentials_require_the_configured_team_and_a_writer_role() {
    let db = Memory::default();
    let path = "/v1/secrets";
    assert_eq!(call_store(&db, Headers::new(), path, None).0, 401);
    for key in [
        "x-cell-realm-id",
        "x-cell-workspace-id",
        "x-cell-workspace-role",
    ] {
        let mut headers = member("owner");
        headers.set(key, b"other".to_vec());
        assert_eq!(call_store(&db, headers, path, None).0, 403);
    }
    let mut change = set("0", "one", "synthetic value");
    change["declarations"] = json!(["PUBLIC_MISSING", "PUBLIC_READY"]);
    assert_eq!(
        call_store(&db, member("viewer"), path, Some(&change)).0,
        403
    );
    let viewer = get(&db, "viewer");
    assert_eq!(viewer["revision"], "0");
    assert!(db.row.lock().unwrap().is_none());
    let owner = get(&db, "owner");
    assert!(open(&owner).is_empty());
    assert!(get(&db, "editor")["key"] == owner["key"]);
    let (status, written) = call_store(&db, member("owner"), path, Some(&change));
    assert_eq!(status, 200);
    assert!(written["key"] != owner["key"]);
    let mut next = set("1", "two", "");
    next["name"] = json!("PUBLIC_READY");
    let confirmed = post(&db, &next, 200);
    assert_eq!(confirmed["last_request_id"], "two");
    let viewer = get(&db, "viewer");
    assert_eq!(
        viewer,
        json!({
            "workspace_id":"team","account_id":"alex","role":"viewer","revision":"2",
            "declarations":["PUBLIC_MISSING","PUBLIC_READY"],"missing":["PUBLIC_MISSING"]
        })
    );
    let mut blair = member("editor");
    blair.set("x-cell-user-id", b"blair".to_vec());
    let colleague = call_store(&db, blair, path, None).1;
    assert_eq!(colleague["last_request_id"], Value::Null);
    assert_eq!(open(&colleague)["PRIVATE_NAME"].value, "synthetic value");
    assert_eq!(open(&colleague)["PUBLIC_READY"].value, "");
    for path in [
        "/v1/secrets?name=PRIVATE_NAME",
        "/v1/secrets?revision=1",
        "/v1/secrets/key",
        "/v1/secrets/snapshot",
    ] {
        let (status, data) = call_store(&db, member("viewer"), path, None);
        assert!(matches!(status, 400 | 404));
        assert!(!data.to_string().contains("PRIVATE_NAME"));
    }
    let response = call(Method::Get, path);
    assert_eq!(response.headers().get("cache-control"), Some("no-store"));
    assert_eq!(call(Method::Put, path).status(), 405);
}

#[test]
fn kv_excludes_keys_values_and_private_names_and_rejects_tampering() {
    let db = Memory::default();
    let body = post(&db, &set("0", "write", "synthetic secret"), 200);
    let row = db.row.lock().unwrap().clone().unwrap();
    let mut stored = serde_json::to_value(&row.value).unwrap();
    for needle in [
        "PRIVATE_NAME",
        "synthetic secret",
        body["key"].as_str().unwrap(),
        &setting("TH_SECRETS_KEK").unwrap(),
    ] {
        assert!(!stored.to_string().contains(needle));
    }
    for (k, v) in [
        ("declarations", json!(["PRIVATE_NAME"])),
        ("receipt", Value::Null),
        ("revision", json!("22")),
        ("snapshot", json!("broken")),
        ("envelope", json!("broken")),
    ] {
        let old = stored[k].take();
        stored[k] = v;
        db.row.lock().unwrap().as_mut().unwrap().value =
            serde_json::from_value(stored.clone()).unwrap();
        for role in ["viewer", "editor"] {
            let (status, problem) = call_store(&db, member(role), "/v1/secrets", None);
            assert_eq!(status, 503);
            assert_eq!(problem["name"], "secrets_unavailable");
            assert!(!problem.to_string().contains("PRIVATE_NAME"));
        }
        stored[k] = old;
    }
    *db.row.lock().unwrap() = Some(row);
    let env = |k: &str| match k {
        "TH_SECRETS_KEK" => Ok("invalid".into()),
        _ => setting(k),
    };
    let req = Request::new(
        Method::Get,
        "/v1/secrets",
        None,
        None,
        member("owner"),
        Vec::new(),
    );
    let result = block_on(route_with_store(req, env, Offline, &db)).unwrap_err();
    assert_eq!(result.name, "secrets_unavailable");
}

#[test]
fn stale_writes_cannot_resurrect_entries_or_silently_replace_identity() {
    let db = Memory::default();
    let first = post(&db, &set("0", "a", "合成 \n 空格=$x"), 200);
    let second = post(&db, &set("1", "b", "replacement"), 200);
    assert_eq!(
        open(&first)["PRIVATE_NAME"].id,
        open(&second)["PRIVATE_NAME"].id
    );
    assert!(first["key"] != second["key"]);
    assert!(
        th_secrets::open(
            "team",
            "2",
            second["snapshot"].as_str().unwrap(),
            first["key"].as_str().unwrap()
        )
        .is_err()
    );
    let remove =
        json!({"operation_id":"c","expected_revision":"2","name":"PRIVATE_NAME","action":"delete"});
    let deleted = post(&db, &remove, 200);
    assert!(open(&deleted).is_empty());
    post(&db, &set("2", "d", "obsolete"), 409);
    post(&db, &remove, 409);
    let absent = json!({"operation_id":"new","expected_revision":"3","name":"PRIVATE_NAME","action":"delete"});
    assert_eq!(post(&db, &absent, 404)["name"], "secret_not_found");
    assert!(deleted == get(&db, "editor"));
    let replaced = post(&db, &set("3", "e", "replacement"), 200);
    assert_ne!(
        open(&first)["PRIVATE_NAME"].id,
        open(&replaced)["PRIVATE_NAME"].id
    );
}

#[test]
fn invalid_or_oversized_updates_preserve_the_winning_revision() {
    let db = Memory::default();
    let first = post(&db, &set("0", "a", ""), 200);
    for (field, invalid) in [
        ("action", json!("write")),
        ("name", json!("PATH")),
        ("value", json!("a\0b")),
        ("value", Value::Null),
        ("extra", json!("unexpected")),
        ("expected_revision", json!("01")),
        ("operation_id", json!(" ")),
        ("value", json!("x".repeat(th_secrets::MAX_VALUE_BYTES + 1))),
        ("declarations", json!(["A", "A"])),
    ] {
        let mut change = set("1", "b", "test");
        change[field] = invalid;
        post(&db, &change, 400);
    }
    assert!(first == get(&db, "editor"));
    let large = "x".repeat(th_secrets::MAX_VALUE_BYTES);
    let full = post(&db, &set("1", "c", &large), 200);
    let mut too_large = set("2", "d", &large);
    too_large["name"] = json!("OTHER");
    post(&db, &too_large, 413);
    assert!(full == get(&db, "editor"));
}

/// Both attempts can read the same precondition. Only the CAS winner can persist.
struct Race(Memory, std::sync::Barrier);
impl Store for Race {
    async fn load(&self) -> Result<Option<resources::Entry<Record>>> {
        self.0.load().await
    }
    async fn save(&self, version: Option<&str>, next: &Record) -> Result<()> {
        self.1.wait();
        self.0.save(version, next).await
    }
}

#[test]
fn racing_operations_cannot_both_commit() {
    let db = Race(Memory::default(), std::sync::Barrier::new(2));
    for rev in ["0", "1"] {
        let run = |name: &str| {
            call_store(
                &db,
                member("editor"),
                "/v1/secrets",
                Some(&set(rev, &format!("{name}{rev}"), name)),
            )
        };
        std::thread::scope(|threads| {
            let other = threads.spawn(|| run("left"));
            let one = run("right");
            let two = other.join().unwrap();
            let (winner, loser) = if one.0 == 200 { (one, two) } else { (two, one) };
            assert_eq!(winner.0, 200);
            assert_eq!(loser.0, 409);
            assert!(get(&db, "editor") == winner.1);
        });
    }
}

struct LostResponse(Memory, bool);
impl Store for LostResponse {
    async fn load(&self) -> Result<Option<resources::Entry<Record>>> {
        self.0.load().await
    }
    async fn save(&self, version: Option<&str>, next: &Record) -> Result<()> {
        if self.1 {
            self.0.save(version, next).await?;
        }
        Err(crate::secrets::UNKNOWN)
    }
}

#[test]
fn uncertain_write_requires_positive_proof_and_never_blindly_retries() {
    let mut db = LostResponse(Memory::default(), true);
    let confirmed = post(&db, &set("0", "a", "accepted"), 200);
    db.1 = false;
    let unknown = post(&db, &set("1", "b", "unconfirmed"), 503);
    assert_eq!(unknown["name"], "secrets_write_unknown");
    assert!(confirmed == get(&db, "editor"));
}
