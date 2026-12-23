//! Workspace-scoped peer registrations and point-to-point agent exchanges.
mod poll;
pub(crate) mod store;

use super::{DENIED, SIGN_IN, authorize, error};
use cell_sdk::{Method, Request, Response};
use history::{Error, INPUT, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use store::Store;
use th_mailbox::{
    Call, Change, Command, Exchange, Key, Page, Profile, Stored, TTL_SECS, Terminal, Withdrawal,
};

const CONFLICT: Error = Error::new(
    409,
    "mailbox_conflict",
    "Reconcile the original mailbox record before retrying.",
);
const RETIRED: Error = Error::new(
    409,
    "mailbox_retired",
    "Check that both original registrations are still active.",
);
const EXPIRED: Error = Error::new(410, "mailbox_expired", "This exchange has expired.");
const LIMIT: Error = Error::new(413, "mailbox_limit", "Reduce the mailbox payload.");
const UNAVAILABLE: Error = Error::new(
    503,
    "mailbox_unavailable",
    "Reconcile the original mailbox request when storage is available.",
);
const DIRECTORY: &str = "team-harness/mail/v1/p/";
const INBOX: &str = "team-harness/mail/v1/i/";

/// A registration withdrawal keeps only opaque identity and retired revisions.
/// Delayed retries must neither recreate an old grant nor remove its replacement.
#[derive(Serialize, Deserialize)]
struct Registration {
    account: String,
    device: String,
    active: Option<Profile>,
    retired: Vec<String>,
}

fn profile_key(id: &str) -> String {
    format!("team-harness/mail/v1/r/{id}")
}

// Only live revisions appear in the list prefix. Registrations are the source
// of authority, so an interrupted index write can never restore a grant.
fn listing(profile: &Profile) -> String {
    format!("{DIRECTORY}{}/{}", profile.peer_id, profile.revision)
}

fn listed_peer(path: &str) -> Option<&str> {
    let (id, rev) = path.strip_prefix(DIRECTORY)?.split_once('/')?;
    (th_mailbox::valid_id(id) && th_mailbox::valid_id(rev)).then_some(id)
}

async fn unlist(store: &impl Store, path: &str) -> Result<()> {
    if let Some(row) = store.get::<bool>(path).await? {
        store.remove(path, &row.version).await?;
    }
    Ok(())
}

async fn refresh(store: &impl Store, profile: &Profile, retire: bool) -> Result<Response> {
    let path = listing(profile);
    if retire {
        unlist(store, &path).await?;
    } else {
        // An accepted grant owns its name before publication. A failed profile
        // CAS cannot poison an existing name, and an exact retry repairs either
        // interrupted index write.
        record_name(store, profile).await?;
        if store.get::<bool>(&path).await?.is_none() {
            store.put(&path, &true, None, None).await?;
        }
        // A late retry can only clean up its own immutable revision.
        if !active(store, profile).await? {
            unlist(store, &path).await?;
            return Err(RETIRED);
        }
    }
    Ok(Response::json(200, profile))
}

// A later unique match cannot establish that a previously used name still
// denotes the same conversation. Retain only digests for this decision.
fn name_key(profile: &Profile) -> String {
    format!(
        "team-harness/mail/v1/n/{:x}",
        Sha256::digest(profile.name.as_bytes())
    )
}

fn endpoint(profile: &Profile) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("{}/{}", profile.peer_id, profile.revision))
    )
}

async fn record_name(store: &impl Store, profile: &Profile) -> Result<()> {
    let key = name_key(profile);
    let binding = endpoint(profile);
    match store.get::<String>(&key).await? {
        Some(entry) if !entry.value.is_empty() && entry.value != binding => {
            store
                .put(&key, &String::new(), Some(&entry.version), None)
                .await
        }
        Some(_) => Ok(()),
        None => store.put(&key, &binding, None, None).await,
    }
}

async fn verify_name(store: &impl Store, profile: &Profile) -> Result<Response> {
    if !profile.valid() {
        return Err(INPUT);
    }
    let saved = store.get::<String>(&name_key(profile)).await?;
    if saved.is_none_or(|row| row.value != endpoint(profile)) {
        return Err(Error::new(
            409,
            "mailbox_name_reused",
            "Use the exact current peer ID.",
        ));
    }
    if !active(store, profile).await? {
        return Err(RETIRED);
    }
    Ok(Response::json(200, profile))
}

async fn registration(
    store: &impl Store,
    account: &str,
    profile: Profile,
    retire: bool,
) -> Result<Response> {
    if !profile.valid() {
        return Err(INPUT);
    }
    if account != profile.account_id {
        return Err(DENIED);
    }
    let key = profile_key(&profile.peer_id);
    let (mut record, previous) = match store.get::<Registration>(&key).await? {
        Some(entry) => (entry.value, Some(entry.version)),
        None => (
            Registration {
                account: account.to_owned(),
                device: profile.device_id.clone(),
                active: None,
                retired: vec![],
            },
            None,
        ),
    };
    if record.account != account || record.device != profile.device_id {
        return Err(DENIED);
    }
    if retire {
        if record.retired.contains(&profile.revision) {
            return refresh(store, &profile, retire).await;
        }
        if let Some(active) = &record.active {
            if *active != profile {
                return Err(CONFLICT);
            }
            // Cover a registration interrupted after the authoritative write.
            // A cancellation of a never-enrolled revision reserves no name.
            record_name(store, active).await?;
        } else if record.retired.len() >= 128 {
            return Err(LIMIT);
        }
        record.retired.push(profile.revision.clone());
        record.active = None;
    } else {
        if record.retired.contains(&profile.revision) {
            return Err(RETIRED);
        }
        if let Some(active) = record.active {
            return if active == profile {
                refresh(store, &profile, retire).await
            } else {
                Err(CONFLICT)
            };
        }
        // Further enrollments after this bound use a fresh endpoint ID.
        if record.retired.len() >= 128 {
            return Err(LIMIT);
        }
        record.active = Some(profile.clone());
    }
    store.put(&key, &record, previous.as_deref(), None).await?;
    refresh(store, &profile, retire).await
}

async fn find(store: &impl Store, cursor: Option<&str>) -> Result<Response> {
    if cursor.is_some_and(|s| listed_peer(s).is_none()) {
        return Err(INPUT);
    }
    let page = store.list(DIRECTORY, cursor, 16).await?;
    let mut items = vec![];
    for key in page.items {
        let id = listed_peer(&key).ok_or(UNAVAILABLE)?;
        if let Some(record) = store.get::<Registration>(&profile_key(id)).await?
            && let Some(profile) = record.value.active
            && listing(&profile) == key
        {
            if !profile.valid() {
                return Err(UNAVAILABLE);
            }
            items.push(profile);
        } else {
            // A crash between retirement and index cleanup left a stale key.
            unlist(store, &key).await?;
        }
    }
    Ok(Response::json(
        200,
        &Page {
            items,
            next_cursor: page.next_cursor,
        },
    ))
}

async fn active(store: &impl Store, peer: &Profile) -> Result<bool> {
    let stored = store
        .get::<Registration>(&profile_key(&peer.peer_id))
        .await?;
    Ok(stored.as_ref().and_then(|e| e.value.active.as_ref()) == Some(peer))
}

fn prefix(account: &str, device: &str) -> String {
    let route = Sha256::digest(format!("{account}\0{device}"));
    format!("{INBOX}{route:x}/")
}

fn exchange_key(key: &Key) -> String {
    format!(
        "{}{}",
        prefix(&key.recipient_account, &key.destination),
        key.request_id
    )
}

fn request_digest(e: &Exchange) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&e.original()).map_err(|_| INPUT)?)
    ))
}

fn terminal(e: &Exchange, include_reply: bool) -> Result<Terminal> {
    Ok(Terminal {
        request_id: e.request_id.clone(),
        digest: request_digest(e)?,
        version: e.version,
        received: e.received,
        reply: if include_reply { e.reply.clone() } else { None },
        reply_received: e.reply_received,
        cancelled: e.cancelled,
    })
}

fn ttl(expires_at: u64, now: u64) -> Result<u64> {
    let remaining = expires_at.saturating_sub(now);
    if remaining == 0 {
        return Err(EXPIRED);
    }
    if remaining > TTL_SECS + 60 {
        return Err(INPUT);
    }
    Ok(remaining)
}

/// A request ID names one submission across this Workspace, including competing
/// senders. The routing receipt commits the complete original payload digest.
async fn reserve(store: &impl Store, id: &Key, hash: &str, remaining: u64) -> Result<()> {
    let key = format!("team-harness/mail/v1/s/{}", id.request_id);
    let receipt = (id, hash);
    if let Some(entry) = store.get::<(Key, String)>(&key).await? {
        if entry.value.0 != *id || entry.value.1 != hash {
            return Err(CONFLICT);
        }
    } else {
        store.put(&key, &receipt, None, Some(remaining)).await?;
    }
    Ok(())
}

async fn send(
    store: &impl Store,
    account: &str,
    mut exchange: Exchange,
    now: u64,
) -> Result<Exchange> {
    if !exchange.valid()
        || exchange.version != 0
        || exchange.received
        || exchange.reply.is_some()
        || exchange.reply_received
        || exchange.cancelled
        || exchange.retired
    {
        return Err(INPUT);
    }
    let remaining = ttl(exchange.expires_at, now)?;
    if exchange.sender.account_id != account {
        return Err(DENIED);
    }
    if !active(store, &exchange.sender).await? || !active(store, &exchange.recipient).await? {
        return Err(RETIRED);
    }
    let key = exchange_key(&exchange.key());
    if let Some(entry) = store.get::<Stored>(&key).await? {
        return match entry.value {
            Stored::Message(saved) if saved.same_request(&exchange) => Ok(*saved),
            _ => Err(CONFLICT),
        };
    }
    let digest = request_digest(&exchange)?;
    reserve(store, &exchange.key(), &digest, remaining).await?;
    exchange.version = 1;
    let record = Stored::Message(Box::new(exchange.clone()));
    store.put(&key, &record, None, Some(remaining)).await?;
    Ok(exchange)
}

fn on_device(profile: &Profile, account: &str, device: &str) -> bool {
    profile.account_id == account && profile.device_id == device
}

fn change_record(e: &mut Exchange, account: &str, device: &str, change: Change) -> Result<bool> {
    let sender = on_device(&e.sender, account, device);
    let recipient = on_device(&e.recipient, account, device);
    match change {
        Change::Check if sender || recipient => Ok(false),
        Change::Reply { reply } if recipient => {
            if !reply.valid() || e.kind != "ask" {
                return Err(INPUT);
            }
            if let Some(saved) = &e.reply {
                return if *saved == reply {
                    Ok(false)
                } else {
                    Err(CONFLICT)
                };
            }
            if e.cancelled {
                return Err(CONFLICT);
            }
            e.received = true;
            e.reply = Some(reply);
            Ok(true)
        }
        Change::Cancel if sender => Ok(!std::mem::replace(&mut e.cancelled, true)),
        Change::Ack { is_reply: false } if recipient => {
            Ok(!std::mem::replace(&mut e.received, true))
        }
        Change::Ack { is_reply: true } if sender => {
            if e.reply.is_none() {
                return Err(CONFLICT);
            }
            Ok(!std::mem::replace(&mut e.reply_received, true))
        }
        _ => Err(DENIED),
    }
}

async fn update(
    store: &impl Store,
    account: &str,
    device: &str,
    key: &Key,
    change: Change,
    now: u64,
) -> Result<Exchange> {
    if !key.valid() || !th_mailbox::valid_id(device) {
        return Err(INPUT);
    }
    let path = exchange_key(key);
    let entry = store.get::<Stored>(&path).await?.ok_or(DENIED)?;
    let Stored::Message(mut e) = entry.value else {
        return Err(DENIED);
    };
    if e.key() != *key {
        return Err(DENIED);
    }
    if !e.valid() || e.retired {
        return Err(UNAVAILABLE);
    }
    let cancel = matches!(change, Change::Cancel);
    let changed = change_record(&mut e, account, device, change)?;
    let remaining = ttl(e.expires_at, now)?;
    let retired = !active(store, &e.sender).await? || !active(store, &e.recipient).await?;
    if !cancel && retired {
        return Err(RETIRED);
    }
    if changed {
        e.version = e.version.checked_add(1).ok_or(UNAVAILABLE)?;
        store
            .put(
                &path,
                &Stored::Message(e.clone()),
                Some(&entry.version),
                Some(remaining),
            )
            .await?;
    }
    e.retired = retired;
    Ok(*e)
}

/// A cancellation can arrive before an in-flight create. Claim that same
/// slot conditionally without sending the message to either server or peer.
async fn withdraw_pending(
    store: &impl Store,
    account: &str,
    attempt: Withdrawal,
    now: u64,
) -> Result<Stored> {
    if !attempt.key.valid()
        || !th_mailbox::valid_id(&attempt.device_id)
        || attempt.digest.len() != 64
        || !attempt.digest.bytes().all(|v| v.is_ascii_hexdigit())
    {
        return Err(INPUT);
    }
    let remaining = ttl(attempt.expires_at, now)?;
    let registration = store
        .get::<Registration>(&profile_key(&attempt.key.sender_id))
        .await?
        .ok_or(DENIED)?
        .value;
    if registration.account != account || registration.device != attempt.device_id {
        return Err(DENIED);
    }
    reserve(store, &attempt.key, &attempt.digest, remaining).await?;
    let path = exchange_key(&attempt.key);
    if let Some(entry) = store.get::<Stored>(&path).await? {
        return match entry.value {
            Stored::Withdrawn(saved) if saved == attempt => Ok(Stored::Withdrawn(saved)),
            Stored::Withdrawn(_) => Err(CONFLICT),
            Stored::Message(_) => update(
                store,
                account,
                &attempt.device_id,
                &attempt.key,
                Change::Cancel,
                now,
            )
            .await
            .map(|e| Stored::Message(Box::new(e))),
        };
    }
    let record = Stored::Withdrawn(attempt);
    store.put(&path, &record, None, Some(remaining)).await?;
    Ok(record)
}

pub(crate) async fn handle(
    request: Request,
    read: &impl Fn(&str) -> Result<String>,
    store: &impl Store,
) -> Result<Response> {
    if request.method() != &Method::Post {
        return Ok(
            error(Error::new(405, "method_not_allowed", "Use POST.")).with_header("allow", "POST")
        );
    }
    request.user().ok_or(SIGN_IN)?;
    let workspace = read("TH_WORKSPACE_ID")?;
    // Each member can communicate as themselves. Publication roles confer no
    // access to other parties' exchanges, even for the Workspace owner.
    let account = authorize(&request, &read("TH_REALM_ID")?, &workspace, false)?;
    if request.query().is_some() {
        return Err(INPUT);
    }
    if request.body().len() > 96 * 1024 {
        return Err(LIMIT);
    }
    let call: Call = serde_json::from_slice(request.body()).map_err(|_| INPUT)?;
    if call.account_id != account || call.workspace_id != workspace {
        return Err(DENIED);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| UNAVAILABLE)?
        .as_secs();
    match call.command {
        Command::Find { cursor } => find(store, cursor.as_deref()).await,
        Command::VerifyName { profile } => verify_name(store, &profile).await,
        Command::CheckPair { sender, recipient } => {
            if !sender.valid() || !recipient.valid() || sender == recipient {
                return Err(INPUT);
            }
            if sender.account_id != account {
                return Err(DENIED);
            }
            if !active(store, &sender).await? || !active(store, &recipient).await? {
                return Err(RETIRED);
            }
            Ok(Response::json(200, &recipient))
        }
        Command::Register { profile } => registration(store, account, profile, false).await,
        Command::Unregister { profile } => registration(store, account, profile, true).await,
        Command::Send { exchange } => Ok(Response::json(
            200,
            &send(store, account, *exchange, now).await?,
        )),
        Command::Update {
            key,
            device_id,
            change,
        } => {
            let saved = update(store, account, &device_id, &key, change, now).await?;
            if saved.retired {
                return Ok(Response::json(
                    200,
                    &terminal(&saved, active(store, &saved.sender).await?)?,
                ));
            }
            Ok(Response::json(200, &saved))
        }
        Command::WithdrawPending { attempt } => {
            let saved = withdraw_pending(store, account, attempt, now).await?;
            if let Stored::Message(e) = &saved
                && e.retired
            {
                return Ok(Response::json(
                    200,
                    &terminal(e, active(store, &e.sender).await?)?,
                ));
            }
            Ok(Response::json(200, &saved))
        }
        Command::Read {
            device_id,
            known,
            cursor,
        } => poll::read(store, account, &device_id, known, cursor.as_deref(), now).await,
    }
}
