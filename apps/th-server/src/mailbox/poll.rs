//! Inbox keys and the sender's known records share a request-ID order.
//! The scan budget limits KV work independently of the response size.
use super::{
    INBOX, INPUT, LIMIT, Registration, Store, UNAVAILABLE, exchange_key, on_device, prefix,
    profile_key, request_digest, terminal,
};
use cell_sdk::Response;
use history::Result;
use std::collections::BTreeMap;
use th_mailbox::{
    Known, MAX_KNOWN, Page, Profile, READ_BATCH, READ_SCAN, ReadPage, Stored, valid_id,
};

fn digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|v| v.is_ascii_hexdigit())
}

fn after<'a>(root: &str, cursor: Option<&'a str>) -> Result<&'a str> {
    let Some(raw) = cursor else { return Ok("") };
    raw.strip_prefix(root)
        .filter(|id| valid_id(id))
        .ok_or(INPUT)
}

/// Check every binding once per page, including records with unchanged event
/// counts. Removing a registration does not edit every exchange referring to it.
#[derive(Default)]
struct Registrations(BTreeMap<String, Option<Profile>>);

impl Registrations {
    async fn current(&mut self, store: &impl Store, profile: &Profile) -> Result<bool> {
        if let Some(saved) = self.0.get(&profile.peer_id) {
            return Ok(saved.as_ref() == Some(profile));
        }
        let saved = store
            .get::<Registration>(&profile_key(&profile.peer_id))
            .await?
            .and_then(|entry| entry.value.active);
        let valid = saved.as_ref() == Some(profile);
        self.0.insert(profile.peer_id.clone(), saved);
        Ok(valid)
    }
}

fn requested(known: Vec<Known>, after: &str) -> Result<BTreeMap<String, Vec<Known>>> {
    let mut queue = BTreeMap::<String, Vec<Known>>::new();
    for entry in known {
        let Known(id, _, route, _, proof) = &entry;
        if !valid_id(id) || !digest(proof) || route.as_deref().is_some_and(|v| !digest(v)) {
            return Err(INPUT);
        }
        if id.as_str() > after {
            // Old duplicate hints must not strand unrelated changes behind them.
            queue.entry(id.clone()).or_default().push(entry);
        }
    }
    Ok(queue)
}

fn merge_inbox(
    queue: &mut BTreeMap<String, Vec<Known>>,
    root: &str,
    start: &str,
    page: &Page<String>,
) -> Result<()> {
    // An empty KV page can still advance over expired keys. Its cursor bounds
    // the scanned range, so later known IDs must wait for the next inbox page.
    let end = page.next_cursor.as_deref();
    if let Some(next) = end {
        let boundary = after(root, Some(next)).map_err(|_| UNAVAILABLE)?;
        if boundary <= start {
            return Err(UNAVAILABLE);
        }
        queue.retain(|id, _| id.as_str() <= boundary);
    }
    for path in &page.items {
        let id = after(root, Some(path)).map_err(|_| UNAVAILABLE)?;
        if id <= start || end.is_some_and(|next| path.as_str() > next) {
            return Err(UNAVAILABLE);
        }
        queue.entry(id.to_owned()).or_default();
    }
    Ok(())
}

pub(super) async fn read(
    store: &impl Store,
    account: &str,
    device: &str,
    known: Vec<Known>,
    cursor: Option<&str>,
    now: u64,
) -> Result<Response> {
    if known.len() > MAX_KNOWN {
        return Err(LIMIT);
    }
    if !valid_id(device) {
        return Err(INPUT);
    }
    let root = prefix(account, device);
    let start = after(&root, cursor)?;
    let mut queue = requested(known, start)?;
    let page = store.list(&root, cursor, READ_SCAN as u64).await?;
    merge_inbox(&mut queue, &root, start, &page)?;
    let mut registrations = Registrations::default();
    let mut result = ReadPage {
        items: vec![],
        retired: vec![],
        next_cursor: None,
    };
    let mut pos = None;
    let mut scan = queue.into_iter().peekable();
    for (id, hints) in scan.by_ref().take(READ_SCAN) {
        pos = Some(format!("{root}{id}"));
        let path = match hints
            .first()
            .and_then(|Known(_, _, route, _, _)| route.as_ref())
        {
            Some(other) => format!("{INBOX}{other}/{id}"),
            None => format!("{root}{id}"),
        };
        let Some(entry) = store.get::<Stored>(&path).await? else {
            continue;
        };
        let Stored::Message(e) = entry.value else {
            continue;
        };
        if e.expires_at <= now {
            continue;
        }
        let sender = on_device(&e.sender, account, device);
        let recipient = on_device(&e.recipient, account, device);
        if !(recipient || sender && !hints.is_empty()) {
            continue;
        }
        if !e.valid() || e.retired || path != exchange_key(&e.key()) {
            return Err(UNAVAILABLE);
        }
        let sender_active = registrations.current(store, &e.sender).await?;
        let retired = !sender_active || !registrations.current(store, &e.recipient).await?;
        // A matching version can suppress a response. Only a matching input
        // digest can authorize a change for an already known exchange.
        if hints
            .iter()
            .any(|Known(_, v, _, ended, _)| *v == e.version && *ended == retired)
        {
            continue;
        }
        if !hints.is_empty() {
            let proof = request_digest(&e)?;
            if !hints
                .iter()
                .any(|Known(_, _, _, _, digest)| digest == &proof)
            {
                continue;
            }
        }
        if retired {
            if hints.is_empty() {
                continue;
            }
            result.retired.push(terminal(&e, sender && sender_active)?);
        } else {
            result.items.push(*e);
        }
        if result.items.len() + result.retired.len() == READ_BATCH {
            break;
        }
    }
    result.next_cursor = if scan.peek().is_some() {
        Some(pos.ok_or(UNAVAILABLE)?)
    } else {
        page.next_cursor
    };
    if result.items.is_empty() && result.retired.is_empty() && result.next_cursor.is_none() {
        return Ok(Response::new(204));
    }
    Ok(Response::json(200, &result))
}
