//! Outbound HTTPS for one verified connection. Return only typed responses and
//! fixed diagnostics so service bodies and session headers never enter logs.
use super::store::{Registry, Route};
use crate::{Error, Result, identity, workspace::TeamConnection};
use reqwest::{blocking::Client, header::HeaderValue, redirect::Policy};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::Read,
    sync::OnceLock,
    time::{Duration, Instant},
};
use th_mailbox::{
    Call, Change, Command, Known, Page, READ_BATCH, ReadPage, Stored, Terminal, Withdrawal,
};
pub use th_mailbox::{Exchange, MAX_KNOWN, MAX_TEXT, Profile, READ_SCAN, Reply, TTL_SECS};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

fn invalid() -> Error {
    Error::new(
        1,
        "MAILBOX_INVALID",
        "The team mailbox returned an unverifiable response.",
    )
}

fn network() -> Error {
    Error::new(
        1,
        "MAILBOX_UNAVAILABLE",
        "Check connectivity and reconcile the original request.",
    )
}

fn retired() -> Error {
    Error::new(
        4,
        "MAILBOX_RETIRED",
        "Check the original team registrations and both memberships.",
    )
}

fn conflict() -> Error {
    Error::new(
        4,
        "MAILBOX_CONFLICT",
        "Reconcile the saved exchange and its original inputs.",
    )
}

fn client() -> Result<&'static Client> {
    static HTTP: OnceLock<Client> = OnceLock::new();
    if let Some(client) = HTTP.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| network())?;
    Ok(HTTP.get_or_init(|| client))
}

// Record definitive denials at the authenticated boundary for both the CLI
// and daemon. Local handoff races do not revoke access for an entire route.
fn authenticated<T>(c: &TeamConnection, send: impl FnOnce(&str) -> Result<T>) -> Result<T> {
    let before = Registry::load()?;
    let (server, token) = identity::mailbox_session(&c.record)?;
    if server != c.server {
        return Err(invalid());
    }
    let route = Route::new(c, &before.device);
    // Workers and CLI commands share the daemon's service deadline. Check
    // before each request, including follow-ups to a successful lookup.
    let remaining = route.retry_after()?;
    if !remaining.is_zero() {
        let seconds = remaining
            .as_secs()
            .saturating_add(u64::from(remaining.subsec_nanos() != 0));
        return Err(Error::new(
            1,
            "MAILBOX_THROTTLED",
            "Wait for the service retry deadline.",
        )
        .data(json!({"retry_after":seconds, "deferred":true})));
    }
    let mut result = send(&token);
    if let Err(e) = &mut result {
        if matches!(
            e.code.as_str(),
            "MAILBOX_ACCESS_DENIED" | "MAILBOX_UNSUPPORTED" | "ACCESS_DENIED" | "LOGIN_REQUIRED"
        ) {
            route.suspend(&token, &e.code, &before)?;
        }
        let requested = e.data["retry_after"].as_u64().unwrap_or_default();
        let throttle = matches!(
            e.code.as_str(),
            "MAILBOX_THROTTLED" | "IDENTITY_RATE_LIMITED"
        );
        let delay = requested.max(if throttle { 2 } else { 0 });
        if delay > 0 && route.defer(delay).is_err() {
            e.data["defer_failed"] = json!(true);
        }
    }
    result
}

fn accounts(c: &TeamConnection) -> Result<HashSet<String>> {
    authenticated(c, |token| {
        identity::mailbox_members(&c.record, token, client()?)
    })
}

fn invoke<T: DeserializeOwned>(c: &TeamConnection, command: Command) -> Result<Option<T>> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let send = |cmd| authenticated(c, |token| request(c, cmd, token, deadline));
    // Each foreground command can start with a cold connection. Retry only
    // the directory lookup, rechecking credentials and the route deadline.
    // Polling owns its backoff and writes require receipt reconciliation.
    let retry = matches!(command, Command::Find { .. }).then(|| command.clone());
    let result = send(command);
    if let Some(lookup) = retry
        && result
            .as_ref()
            .is_err_and(|e| e.code == "MAILBOX_UNAVAILABLE" && e.data["connection_failed"] == true)
        && deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(1)
    {
        std::thread::sleep(Duration::from_millis(250));
        return send(lookup);
    }
    result
}
fn request<T: DeserializeOwned>(
    c: &TeamConnection,
    command: Command,
    token: &str,
    deadline: Instant,
) -> Result<Option<T>> {
    let mut session = HeaderValue::from_str(token).map_err(|_| invalid())?;
    session.set_sensitive(true);
    let request = Call {
        account_id: c.account_id.clone(),
        workspace_id: c.workspace_id.clone(),
        command,
    };
    let builder = client()?
        .post(format!("{}v1/mailbox", c.server))
        .header("X-Cell-Session", session)
        .header("X-Cell-Workspace", &c.workspace_id)
        .json(&request);
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(network());
    }
    let response = builder
        .timeout(remaining)
        .send()
        .map_err(|err| network().before_response(&err))?;
    match response.status().as_u16() {
        200 => {}
        204 if matches!(request.command, Command::Read { .. }) => return Ok(None),
        401 | 403 => {
            return Err(Error::new(
                3,
                "MAILBOX_ACCESS_DENIED",
                "Verify the selected team and sign in again with th login.",
            ));
        }
        404 | 405 => {
            return Err(Error::new(
                3,
                "MAILBOX_UNSUPPORTED",
                "This service does not support agent mailboxes.",
            ));
        }
        409 | 412 => {
            let problem: serde_json::Value =
                serde_json::from_reader(response.take(2048)).unwrap_or_default();
            return Err(if problem["name"] == "mailbox_retired" {
                retired()
            } else if problem["name"] == "mailbox_changed" {
                Error::new(
                    1,
                    "MAILBOX_CHANGED",
                    "Reconcile the concurrent operation against the same record.",
                )
            } else if problem["name"] == "mailbox_name_reused" {
                Error::new(
                    4,
                    "AGENT_ID_REQUIRED",
                    "This name has been reused. Select the exact peer ID from th agent find.",
                )
            } else {
                conflict()
            });
        }
        410 => {
            return Err(Error::new(
                4,
                "MAILBOX_EXPIRED",
                "The remote exchange has expired.",
            ));
        }
        413 | 400 | 422 => {
            return Err(Error::input(
                "MAILBOX_INPUT",
                "Check the profile, route and message size.",
            ));
        }
        429 | 500..=599 => {
            let mut error = network();
            if response.status().as_u16() == 429 {
                "MAILBOX_THROTTLED".clone_into(&mut error.code);
            }
            return Err(
                error.data(json!({"retry_after":crate::runtime::retry_after(response.headers())}))
            );
        }
        _ => return Err(network()),
    }
    let mut body = vec![];
    response
        .take(512 * 1024 + 1)
        .read_to_end(&mut body)
        .map_err(|_| network())?;
    if body.len() > 512 * 1024 {
        return Err(invalid());
    }
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| invalid())
}

fn call<T: DeserializeOwned>(c: &TeamConnection, command: Command) -> Result<T> {
    invoke(c, command)?.ok_or_else(invalid)
}

fn registration(c: &TeamConnection, p: &Profile, remove: bool) -> Result<()> {
    if !p.valid() || p.account_id != c.account_id {
        return Err(Error::input(
            "MAILBOX_PROFILE",
            "Check the profile, account, project label and registration.",
        ));
    }
    let profile = p.clone();
    let cmd = if remove {
        Command::Unregister { profile }
    } else {
        Command::Register { profile }
    };
    if call::<Profile>(c, cmd)? != *p {
        return Err(invalid());
    }
    Ok(())
}

pub fn probe(c: &TeamConnection) -> Result<()> {
    call::<Page<Profile>>(c, Command::Find { cursor: None })?;
    Ok(())
}

pub fn after(cursor: Option<&str>) -> &str {
    cursor
        .and_then(|s| s.rsplit_once('/'))
        .map_or("", |(_, id)| id)
}

pub fn register(c: &TeamConnection, p: &Profile) -> Result<()> {
    registration(c, p, false)
}
pub fn unregister(c: &TeamConnection, p: &Profile) -> Result<()> {
    registration(c, p, true)
}

pub fn find(c: &TeamConnection) -> Result<Vec<Profile>> {
    let start = Instant::now();
    let mut result = vec![];
    let mut cursor = None;
    let mut seen = HashSet::new();
    loop {
        let page = call::<Page<Profile>>(
            c,
            Command::Find {
                cursor: cursor.clone(),
            },
        )?;
        if page
            .items
            .iter()
            .any(|p| !p.valid() || !seen.insert(p.peer_id.clone()))
        {
            return Err(invalid());
        }
        result.extend(page.items);
        if page.next_cursor.is_none() {
            break;
        }
        if start.elapsed() > Duration::from_secs(24) {
            return Err(network());
        }
        if result.len() > 4096 || page.next_cursor == cursor {
            return Err(invalid());
        }
        cursor = page.next_cursor;
    }
    let accounts = accounts(c)?;
    result.retain(|p| accounts.contains(&p.account_id));
    Ok(result)
}

pub fn verify_name(c: &TeamConnection, profile: &Profile) -> Result<()> {
    let next: Profile = call(
        c,
        Command::VerifyName {
            profile: profile.clone(),
        },
    )?;
    if next != *profile {
        return Err(invalid());
    }
    Ok(())
}

fn member(c: &TeamConnection, device: &str, e: &Exchange) -> bool {
    [&e.sender, &e.recipient]
        .iter()
        .any(|p| p.account_id == c.account_id && p.device_id == device)
}

fn consistent(e: &Exchange, next: &Exchange) -> bool {
    next.same_request(e)
        && (!e.retired || next.retired)
        && (next == e
            || (next.retired
                && !e.retired
                && next.version == e.version
                && next.received == e.received
                && next.reply == e.reply
                && next.reply_received == e.reply_received
                && next.cancelled == e.cancelled)
            || (next.version > e.version
                && (!e.received || next.received)
                && (!e.reply_received || next.reply_received)
                && (!e.cancelled || next.cancelled)
                && e.reply
                    .as_ref()
                    .is_none_or(|reply| next.reply.as_ref() == Some(reply))))
}

fn verify(e: &Exchange, next: Exchange) -> Result<Exchange> {
    if !next.valid() || next.version == 0 || !consistent(e, &next) {
        return Err(invalid());
    }
    Ok(next)
}

// A local withdrawal can win during preflight. None means there is no
// network result to reconcile and no service failure to back off from.
pub fn send(
    c: &TeamConnection,
    e: &Exchange,
    admit: impl FnOnce() -> Result<bool>,
) -> Result<Option<Exchange>> {
    if c.account_id != e.sender.account_id || !e.valid() || e.retired {
        return Err(invalid());
    }
    // Check support and both exact destinations before sending any message.
    members(c, e)?;
    let recipient: Profile = call(
        c,
        Command::CheckPair {
            sender: Box::new(e.sender.clone()),
            recipient: Box::new(e.recipient.clone()),
        },
    )?;
    if recipient != e.recipient {
        return Err(invalid());
    }
    if !admit()? {
        return Ok(None);
    }
    let next = call(
        c,
        Command::Send {
            exchange: Box::new(e.clone()),
        },
    )?;
    verify(e, next).map(Some)
}

fn update(c: &TeamConnection, e: &Exchange, device: &str, change: Change) -> Result<Exchange> {
    if e.retired {
        return Err(retired());
    }
    if !member(c, device, e) || !e.valid() {
        return Err(invalid());
    }
    let next = call(
        c,
        Command::Update {
            key: e.key(),
            device_id: device.to_owned(),
            change,
        },
    )?;
    verify(e, next)
}

fn members(c: &TeamConnection, e: &Exchange) -> Result<()> {
    let accounts = accounts(c)?;
    if !accounts.contains(&e.sender.account_id) || !accounts.contains(&e.recipient.account_id) {
        return Err(retired());
    }
    Ok(())
}

pub fn check(c: &TeamConnection, e: &Exchange, device: &str) -> Result<Exchange> {
    members(c, e)?;
    update(c, e, device, Change::Check)
}

pub fn reply(
    c: &TeamConnection,
    e: &Exchange,
    r: &Reply,
    admit: impl FnOnce() -> Result<bool>,
) -> Result<Option<Exchange>> {
    if e.recipient.account_id != c.account_id || !r.valid() {
        return Err(invalid());
    }
    let checked = check(c, e, &e.recipient.device_id)?;
    if checked.reply.as_ref().is_some_and(|saved| saved != r) {
        return Err(conflict());
    }
    if checked != *e {
        // Import a withdrawal, retirement or prior successful write first.
        return Ok(Some(checked));
    }
    if !admit()? {
        return Ok(None);
    }
    let next = update(
        c,
        e,
        &e.recipient.device_id,
        Change::Reply { reply: r.clone() },
    )?;
    if next.reply.as_ref() != Some(r) {
        return Err(invalid());
    }
    Ok(Some(next))
}

fn proof(e: &Exchange) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&e.original())?)
    ))
}

fn merge_retired(e: &Exchange, status: Terminal) -> Result<Exchange> {
    if e.request_id != status.request_id || proof(e)? != status.digest {
        return Err(invalid());
    }
    verify(
        e,
        Exchange {
            retired: true,
            version: status.version,
            received: status.received,
            cancelled: status.cancelled,
            reply: status.reply.or_else(|| e.reply.clone()),
            reply_received: status.reply_received,
            ..e.clone()
        },
    )
}

pub fn cancel(c: &TeamConnection, e: &Exchange) -> Result<Exchange> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Evidence {
        Retired(Terminal),
        Pending(Stored),
        Saved(Box<Exchange>),
    }
    if !e.valid() || e.sender.account_id != c.account_id {
        return Err(invalid());
    }
    let attempt = Withdrawal {
        key: e.key(),
        device_id: e.sender.device_id.clone(),
        expires_at: e.expires_at,
        digest: proof(e)?,
    };
    let cmd = if e.version == 0 {
        Command::WithdrawPending {
            attempt: attempt.clone(),
        }
    } else {
        Command::Update {
            key: e.key(),
            device_id: e.sender.device_id.clone(),
            change: Change::Cancel,
        }
    };
    let next = match call(c, cmd)? {
        Evidence::Retired(status) => merge_retired(e, status)?,
        Evidence::Pending(Stored::Message(saved)) | Evidence::Saved(saved) => verify(e, *saved)?,
        Evidence::Pending(Stored::Withdrawn(saved)) if e.version == 0 && saved == attempt => {
            Exchange {
                version: 1,
                cancelled: true,
                ..e.clone()
            }
        }
        Evidence::Pending(Stored::Withdrawn(_)) => return Err(invalid()),
    };
    if !next.cancelled {
        return Err(invalid());
    }
    Ok(next)
}

pub fn ack(c: &TeamConnection, e: &Exchange, is_reply: bool) -> Result<Exchange> {
    let device = if is_reply {
        &e.sender.device_id
    } else {
        &e.recipient.device_id
    };
    let next = update(c, e, device, Change::Ack { is_reply })?;
    if !(if is_reply {
        next.reply_received
    } else {
        next.received
    }) {
        return Err(invalid());
    }
    Ok(next)
}

pub fn read(
    c: &TeamConnection,
    device: &str,
    known: &[Exchange],
    cursor: Option<&str>,
) -> Result<Page> {
    if !th_mailbox::valid_id(device)
        || known.len() > MAX_KNOWN
        || known.iter().any(|e| !e.valid() || !member(c, device, e))
    {
        return Err(invalid());
    }
    let mut window = Vec::new();
    for e in known
        .iter()
        .filter(|e| e.request_id.as_str() > after(cursor))
        .take(READ_SCAN + 1)
    {
        let destination = (e.recipient.account_id != c.account_id
            || e.recipient.device_id != device)
            .then(|| {
                format!(
                    "{:x}",
                    Sha256::digest(format!(
                        "{}\0{}",
                        e.recipient.account_id, e.recipient.device_id
                    ))
                )
            });
        window.push(Known(
            e.request_id.clone(),
            e.version,
            destination,
            e.retired,
            proof(e)?,
        ));
    }
    let Some(page) = invoke::<ReadPage>(
        c,
        Command::Read {
            device_id: device.to_owned(),
            known: window,
            cursor: cursor.map(str::to_owned),
        },
    )?
    else {
        return Ok(Page {
            items: Vec::new(),
            next_cursor: None,
        });
    };
    if (page.items.is_empty() && page.retired.is_empty() && page.next_cursor.is_none())
        || page.items.len() + page.retired.len() > READ_BATCH
        || page.items.iter().any(|e| {
            !e.valid()
                || e.version == 0
                || e.retired
                || !member(c, device, e)
                || known
                    .iter()
                    .any(|old| old.key() == e.key() && !consistent(old, e))
        })
        || page
            .next_cursor
            .as_deref()
            .is_some_and(|v| v.is_empty() || v.len() > 1024 || Some(v) == cursor)
    {
        return Err(invalid());
    }
    let mut items = page.items;
    for status in page.retired {
        let e = known
            .iter()
            .find(|e| {
                e.request_id == status.request_id && proof(e).is_ok_and(|p| p == status.digest)
            })
            .ok_or_else(invalid)?;
        if status.reply.is_some()
            && (e.sender.device_id != device || e.sender.account_id != c.account_id)
        {
            return Err(invalid());
        }
        items.push(merge_retired(e, status)?);
    }
    Ok(Page {
        items,
        next_cursor: page.next_cursor,
    })
}
