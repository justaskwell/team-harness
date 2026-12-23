use super::*;
use crate::mailbox::store::Store;
use cell_sdk::resources::Entry;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    future::ready,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use th_mailbox::{Call, Change, Command, Exchange, Page, Profile, Reply, Withdrawal};

#[derive(Default)]
pub(super) struct Memory(Mutex<BTreeMap<String, Entry<Value>>>);

impl Store for Memory {
    fn get<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> impl Future<Output = Result<Option<Entry<T>>>> {
        ready(Ok(self.0.lock().unwrap().get(key).map(|entry| Entry {
            value: serde_json::from_value(entry.value.clone()).unwrap(),
            version: entry.version.clone(),
            expires_at: entry.expires_at,
        })))
    }
    fn put<T: Serialize>(
        &self,
        key: &str,
        data: &T,
        previous: Option<&str>,
        ttl: Option<u64>,
    ) -> impl Future<Output = Result<()>> {
        let mut rows = self.0.lock().unwrap();
        let existing = rows.get(key);
        if existing.map(|r| r.version.as_str()) != previous {
            return ready(Err(Error::new(409, "mailbox_changed", "Stale version.")));
        }
        let next = Entry {
            value: serde_json::to_value(data).unwrap(),
            version: th_secrets::new_id().unwrap(),
            expires_at: existing.map_or_else(
                || ttl.map(|v| i64::try_from(now() + v).unwrap()),
                |r| r.expires_at,
            ),
        };
        rows.insert(key.to_owned(), next);
        ready(Ok(()))
    }
    fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        count: u64,
    ) -> impl Future<Output = Result<Page<String>>> {
        let rows = self.0.lock().unwrap();
        let mut remaining = rows
            .keys()
            .filter(|k| k.starts_with(prefix) && after.is_none_or(|a| k.as_str() > a));
        let items: Vec<_> = remaining
            .by_ref()
            .take(usize::try_from(count).unwrap())
            .cloned()
            .collect();
        let next_cursor = remaining.next().and_then(|_| items.last().cloned());
        ready(Ok(Page { items, next_cursor }))
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn id(i: usize) -> String {
    format!("10101010-0000-4000-8000-{i:012}")
}

fn peer(account: &str, device: usize) -> Profile {
    Profile {
        account_id: account.to_string(),
        device_id: id(device),
        peer_id: id(100 + device),
        revision: id(200 + device),
        name: format!("peer-{device}"),
        charter: "Inspect tests".into(),
        project: "demo".into(),
    }
}

fn api(db: &Memory, who: &Profile, command: Command, status: u16) -> Value {
    let mut headers = member(if who.account_id == "chen" {
        "owner"
    } else {
        "viewer"
    });
    headers.set("x-cell-user-id", who.account_id.as_bytes().to_vec());
    let body = Call {
        account_id: who.account_id.clone(),
        workspace_id: "team".into(),
        command,
    };
    let request = Request::new(
        Method::Post,
        "/v1/mailbox",
        None,
        None,
        headers,
        serde_json::to_vec(&body).unwrap(),
    );
    let response = block_on(crate::mailbox::handle(request, &setting, db)).unwrap_or_else(error);
    assert_eq!(response.status(), status);
    if status == 204 {
        assert_eq!(response.body(), b"");
        Value::Null
    } else {
        serde_json::from_slice(response.body()).unwrap()
    }
}

fn register(db: &Memory, p: &Profile) {
    api(db, p, Command::Register { profile: p.clone() }, 200);
}

fn message(sender: &Profile, recipient: &Profile, n: usize) -> Exchange {
    Exchange {
        request_id: id(300 + n),
        sender: sender.clone(),
        recipient: recipient.clone(),
        kind: "ask".into(),
        text: "Check a revision".into(),
        expires_at: now() + 600,
        version: 0,
        received: false,
        reply: None,
        reply_received: false,
        cancelled: false,
    }
}

fn send(db: &Memory, who: &Profile, e: &Exchange, status: u16) -> Value {
    api(
        db,
        who,
        Command::Send {
            exchange: Box::new(e.clone()),
        },
        status,
    )
}

fn change(db: &Memory, p: &Profile, e: &Exchange, change: Change, status: u16) -> Value {
    api(
        db,
        p,
        Command::Update {
            key: e.key(),
            device_id: p.device_id.clone(),
            change,
        },
        status,
    )
}

fn read(
    db: &Memory,
    p: &Profile,
    known: &[&Exchange],
    cursor: Option<String>,
    status: u16,
) -> Value {
    api(
        db,
        p,
        Command::Read {
            device_id: p.device_id.clone(),
            known: known.iter().map(|e| (e.key(), 1)).collect(),
            cursor,
        },
        status,
    )
}

#[test]
fn account_device_and_current_grants_scope_every_exchange() {
    let db = Memory::default();
    let (a, b, owner) = (peer("alex", 1), peer("alex", 2), peer("chen", 3));
    for p in [&a, &b, &owner] {
        register(&db, p);
    }
    let msg = message(&a, &b, 1);
    send(&db, &owner, &msg, 403);
    send(&db, &a, &msg, 200);
    read(&db, &owner, &[&msg], None, 204);
    read(&db, &peer("alex", 4), &[&msg], None, 204);
    change(&db, &owner, &msg, Change::Check, 403);
    change(&db, &b, &msg, Change::Cancel, 403);
    api(&db, &owner, Command::Unregister { profile: b.clone() }, 403);
    let reply = Change::Reply {
        reply: Reply {
            text: "Evidence".into(),
            outcome: "answered".into(),
        },
    };
    change(&db, &a, &msg, reply.clone(), 403);
    assert_eq!(
        read(&db, &b, &[], None, 200)["items"][0]["request_id"],
        msg.request_id
    );
    change(&db, &b, &msg, reply, 200);
    change(&db, &a, &msg, Change::Ack { is_reply: true }, 200);
    api(&db, &b, Command::Unregister { profile: b.clone() }, 200);
    change(&db, &a, &msg, Change::Check, 409);
    read(&db, &b, &[], None, 204);
    api(&db, &b, Command::Register { profile: b.clone() }, 409);
    let newer = Profile {
        revision: id(900),
        ..b.clone()
    };
    register(&db, &newer);
    api(&db, &b, Command::Unregister { profile: b.clone() }, 200);
    send(&db, &a, &message(&a, &newer, 2), 200);
    change(&db, &a, &msg, Change::Check, 409);
}

#[test]
fn name_reassignment_permanently_requires_an_exact_peer_id() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    let c = Profile {
        name: b.name.clone(),
        ..peer("chen", 3)
    };
    let name = |p: &Profile| Command::VerifyName { profile: p.clone() };
    register(&db, &a);
    register(&db, &b);
    register(&db, &b);
    api(&db, &a, name(&b), 200);
    api(&db, &b, Command::Unregister { profile: b.clone() }, 200);
    register(&db, &c);
    let response = api(&db, &a, name(&c), 409);
    assert_eq!(response["name"], "mailbox_name_reused");
    let pair = |p: &Profile| Command::CheckPair {
        sender: Box::new(a.clone()),
        recipient: Box::new(p.clone()),
    };
    api(&db, &a, pair(&b), 409);
    api(&db, &b, pair(&c), 403);
    api(&db, &a, pair(&c), 200);
    send(&db, &a, &message(&a, &b, 1), 409);
    send(&db, &a, &message(&a, &c, 2), 200);
    api(&db, &c, Command::Unregister { profile: c.clone() }, 200);
    let replacement = Profile {
        revision: id(900),
        ..b.clone()
    };
    register(&db, &replacement);
    api(&db, &a, name(&replacement), 409);
    send(&db, &a, &message(&a, &replacement, 3), 200);
}

#[test]
fn exact_retries_cannot_retarget_revive_or_replace_an_answer() {
    let db = Memory::default();
    let (a, b, c) = (peer("alex", 1), peer("blair", 2), peer("chen", 3));
    for p in [&a, &b, &c] {
        register(&db, p);
    }
    let msg = message(&a, &b, 1);
    let accepted = send(&db, &a, &msg, 200);
    assert_eq!(send(&db, &a, &msg, 200), accepted);
    send(
        &db,
        &a,
        &Exchange {
            recipient: c,
            ..msg.clone()
        },
        409,
    );
    send(
        &db,
        &a,
        &Exchange {
            text: "revised".into(),
            ..msg.clone()
        },
        409,
    );
    send(
        &db,
        &a,
        &Exchange {
            expires_at: now() - 1,
            ..msg.clone()
        },
        410,
    );
    send(
        &db,
        &a,
        &Exchange {
            received: true,
            ..msg.clone()
        },
        400,
    );
    let answer = |v: &str| Change::Reply {
        reply: Reply {
            text: v.into(),
            outcome: "blocked".into(),
        },
    };
    let answered = change(&db, &b, &msg, answer("missing input"), 200);
    assert_eq!(
        change(&db, &b, &msg, answer("missing input"), 200),
        answered
    );
    change(&db, &b, &msg, answer("other"), 409);
    let withdrawn = change(&db, &a, &msg, Change::Cancel, 200);
    assert_eq!(withdrawn["reply"], answered["reply"]);
    assert_eq!(withdrawn["expires_at"], msg.expires_at);
    assert_eq!(send(&db, &a, &msg, 200), withdrawn);
    let second = message(&a, &b, 2);
    send(&db, &a, &second, 200);
    change(&db, &a, &second, Change::Cancel, 200);
    change(&db, &b, &second, answer("late"), 409);
    let notice = Exchange {
        kind: "tell".into(),
        ..message(&a, &b, 3)
    };
    send(&db, &a, &notice, 200);
    change(&db, &b, &notice, answer("unexpected"), 400);
}

#[test]
fn continuation_is_not_quiet_and_both_directions_progress() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    register(&db, &a);
    register(&db, &b);
    let mut msgs = vec![];
    for i in 0..4 {
        let incoming = message(&b, &a, i);
        send(&db, &b, &incoming, 200);
        let outgoing = message(&a, &b, i + 4);
        send(&db, &a, &outgoing, 200);
        msgs.extend([incoming, outgoing]);
    }
    change(&db, &b, &msgs[7], Change::Ack { is_reply: false }, 200);
    let known: Vec<_> = msgs.iter().take(6).chain([&msgs[7]]).collect();
    let first = read(&db, &a, &known, None, 200);
    assert_eq!(first["items"], json!([]));
    let cursor = first["next_cursor"].as_str().unwrap().to_string();
    let last = read(&db, &a, &known, Some(cursor.clone()), 200);
    assert_eq!(last["items"][0]["request_id"], msgs[6].request_id);
    assert_eq!(last["items"][1]["received"], true);
    assert!(last["next_cursor"].is_null());
    read(&db, &b, &known, Some(cursor), 400);
    read(&db, &a, &known, Some("{}".into()), 400);
    let mut empty = serde_json::from_str::<Value>(first["next_cursor"].as_str().unwrap()).unwrap();
    empty["incoming"] = Value::Null;
    empty["outgoing"] = Value::Null;
    read(&db, &a, &known, Some(empty.to_string()), 400);
}

#[test]
fn withdrawal_after_uncertain_submission_protects_both_commit_orderings() {
    let db = Memory::default();
    let (a, b, c) = (peer("alex", 1), peer("blair", 2), peer("chen", 3));
    for p in [&a, &b, &c] {
        register(&db, p);
    }
    let cancel = |e: &Exchange| Command::WithdrawPending {
        attempt: Withdrawal {
            key: e.key(),
            device_id: e.sender.device_id.clone(),
            expires_at: e.expires_at,
            digest: format!("{:x}", Sha256::digest(serde_json::to_vec(e).unwrap())),
        },
    };
    let before = message(&a, &b, 1);
    api(&db, &b, cancel(&before), 403);
    api(&db, &c, cancel(&before), 403);
    let marker = api(&db, &a, cancel(&before), 200);
    assert_eq!(marker["withdrawn"]["key"]["request_id"], before.request_id);
    assert_eq!(api(&db, &a, cancel(&before), 200), marker);
    assert!(!marker.to_string().contains(&before.text));
    send(&db, &a, &before, 409);
    send(
        &db,
        &a,
        &Exchange {
            recipient: c,
            ..before.clone()
        },
        409,
    );
    read(&db, &b, &[], None, 204);
    let after = message(&a, &b, 2);
    send(&db, &a, &after, 200);
    let changed = Exchange {
        text: "retargeted".into(),
        ..after.clone()
    };
    api(&db, &a, cancel(&changed), 409);
    assert_eq!(
        change(&db, &b, &after, Change::Check, 200)["cancelled"],
        false
    );
    let withdrawn = api(&db, &a, cancel(&after), 200);
    assert_eq!(withdrawn["message"]["cancelled"], true);
    assert_eq!(api(&db, &a, cancel(&after), 200), withdrawn);
    assert_eq!(read(&db, &b, &[], None, 200)["items"][0]["cancelled"], true);
}

#[test]
fn invalid_profiles_and_oversized_utf8_are_rejected_before_storage() {
    let db = Memory::default();
    let (a, b) = (peer("alex", 1), peer("blair", 2));
    for profile in [
        Profile {
            name: id(1),
            ..a.clone()
        },
        Profile {
            project: "/private/checkout".into(),
            ..a.clone()
        },
        Profile {
            charter: "x".repeat(1025),
            ..a.clone()
        },
    ] {
        api(&db, &a, Command::Register { profile }, 400);
    }
    assert!(db.0.lock().unwrap().is_empty());
    register(&db, &a);
    register(&db, &b);
    let mut e = message(&a, &b, 1);
    e.text = "节".repeat(2731);
    send(&db, &a, &e, 400);
    e.text.pop();
    e.text.push_str("OK");
    send(&db, &a, &e, 200);
    let r = Reply {
        text: "x".repeat(th_mailbox::MAX_TEXT + 1),
        outcome: "answered".into(),
    };
    change(&db, &b, &e, Change::Reply { reply: r }, 400);
    assert_eq!(change(&db, &a, &e, Change::Check, 200)["version"], 1);
}
