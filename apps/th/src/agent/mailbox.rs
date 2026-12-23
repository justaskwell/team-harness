//! Outbound HTTPS for one verified connection. Return only typed responses and
//! fixed diagnostics so service bodies and session headers never enter logs.
use crate::{Error, Result, identity, workspace::TeamConnection};
use reqwest::{blocking::Client, header::HeaderValue, redirect::Policy};
use serde::de::DeserializeOwned;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::Read,
    sync::OnceLock,
    time::{Duration, Instant},
};
use th_mailbox::{Call, Change, Command, Page, READ_BATCH, Stored, Withdrawal};
pub use th_mailbox::{Exchange, MAX_KNOWN, MAX_TEXT, Profile, Reply, TTL_SECS};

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

fn client() -> Result<&'static Client> {
    static HTTP: OnceLock<Client> = OnceLock::new();
    if let Some(client) = HTTP.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| network())?;
    Ok(HTTP.get_or_init(|| client))
}

fn retry_after(response: &reqwest::blocking::Response) -> Option<u64> {
    let header = response.headers().get("retry-after")?.to_str().ok()?;
    header.parse().ok().or_else(|| {
        let t = chrono::DateTime::parse_from_rfc2822(header)
            .ok()?
            .timestamp();
        Some(u64::try_from(t.saturating_sub(chrono::Utc::now().timestamp())).unwrap_or(0))
    })
}

fn invoke<T: DeserializeOwned>(c: &TeamConnection, command: Command) -> Result<Option<T>> {
    let (server, token) = identity::mailbox_session(&c.record)?;
    if server != c.server {
        return Err(invalid());
    }
    let mut session = HeaderValue::from_str(&token).map_err(|_| invalid())?;
    session.set_sensitive(true);
    let request = Call {
        account_id: c.account_id.clone(),
        workspace_id: c.workspace_id.clone(),
        command,
    };
    let response = client()?
        .post(format!("{server}v1/mailbox"))
        .header("X-Cell-Session", session)
        .header("X-Cell-Workspace", &c.workspace_id)
        .json(&request)
        .send()
        .map_err(|_| network())?;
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
                Error::new(
                    4,
                    "MAILBOX_CONFLICT",
                    "Reconcile the saved exchange and its original inputs.",
                )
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
        429 | 503 => {
            let mut error = network();
            if response.status().as_u16() == 429 {
                "MAILBOX_THROTTLED".clone_into(&mut error.code);
            }
            return Err(error.data(json!({"retry_after":retry_after(&response)})));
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
        // Probe support before disclosing the profile to an older service.
        call::<Page<Profile>>(c, Command::Find { cursor: None })?;
        Command::Register { profile }
    };
    if call::<Profile>(c, cmd)? != *p {
        return Err(invalid());
    }
    Ok(())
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
    let accounts = identity::mailbox_members(&c.record)?;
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
        && (next == e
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

pub fn send(c: &TeamConnection, e: &Exchange) -> Result<Exchange> {
    if c.account_id != e.sender.account_id || !e.valid() {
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
    let next = call(
        c,
        Command::Send {
            exchange: Box::new(e.clone()),
        },
    )?;
    verify(e, next)
}

fn update(c: &TeamConnection, e: &Exchange, device: &str, change: Change) -> Result<Exchange> {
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
    let accounts = identity::mailbox_members(&c.record)?;
    if !accounts.contains(&e.sender.account_id) || !accounts.contains(&e.recipient.account_id) {
        return Err(retired());
    }
    Ok(())
}

pub fn check(c: &TeamConnection, e: &Exchange, device: &str) -> Result<Exchange> {
    members(c, e)?;
    update(c, e, device, Change::Check)
}

pub fn reply(c: &TeamConnection, e: &Exchange, r: &Reply) -> Result<Exchange> {
    if e.recipient.account_id != c.account_id || !r.valid() {
        return Err(invalid());
    }
    check(c, e, &e.recipient.device_id)?;
    let next = update(
        c,
        e,
        &e.recipient.device_id,
        Change::Reply { reply: r.clone() },
    )?;
    if next.reply.as_ref() != Some(r) {
        return Err(invalid());
    }
    Ok(next)
}

pub fn cancel(c: &TeamConnection, e: &Exchange) -> Result<Exchange> {
    if !e.valid() || e.sender.account_id != c.account_id {
        return Err(invalid());
    }
    let next = if e.version == 0 {
        let attempt = Withdrawal {
            key: e.key(),
            device_id: e.sender.device_id.clone(),
            expires_at: e.expires_at,
            digest: format!("{:x}", Sha256::digest(serde_json::to_vec(e)?)),
        };
        match call(
            c,
            Command::WithdrawPending {
                attempt: attempt.clone(),
            },
        )? {
            Stored::Message(saved) => verify(e, *saved)?,
            Stored::Withdrawn(saved) if saved == attempt => Exchange {
                version: 1,
                cancelled: true,
                ..e.clone()
            },
            Stored::Withdrawn(_) => return Err(invalid()),
        }
    } else {
        update(c, e, &e.sender.device_id, Change::Cancel)?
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
    let Some(page) = invoke::<Page>(
        c,
        Command::Read {
            device_id: device.to_owned(),
            known: known.iter().map(|e| (e.key(), e.version)).collect(),
            cursor: cursor.map(str::to_owned),
        },
    )?
    else {
        return Ok(Page {
            items: Vec::new(),
            next_cursor: None,
        });
    };
    if (page.items.is_empty() && page.next_cursor.is_none())
        || page.items.len() > 2 * READ_BATCH
        || page.items.iter().any(|e| {
            !e.valid()
                || e.version == 0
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
    Ok(page)
}
