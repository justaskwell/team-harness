//! A check advances both the inbox prefix and the sender's outstanding keys.
//! A continuation can carry no changes. Each new full scan starts at the head.
use super::{INBOX, INPUT, LIMIT, Store, UNAVAILABLE, active, exchange_key, on_device, prefix};
use cell_sdk::Response;
use history::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use th_mailbox::{Key, MAX_KNOWN, Page, READ_BATCH, Stored, valid_id};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    inbox: String,
    incoming: Option<String>,
    outgoing: Option<String>,
}

fn valid_path(path: &str) -> bool {
    let Some((account, route)) = path.strip_prefix(INBOX).and_then(|s| s.split_once('/')) else {
        return false;
    };
    let mut ids = route.split('/');
    account.len() == 64
        && account.bytes().all(|byte| byte.is_ascii_hexdigit())
        && (0..3).all(|_| ids.next().is_some_and(valid_id))
        && ids.next().is_none()
}

impl Position {
    fn load(cursor: Option<&str>, root: &str) -> Result<Self> {
        let Some(raw) = cursor else {
            return Ok(Self {
                inbox: root.to_owned(),
                incoming: Some(String::new()),
                outgoing: Some(String::new()),
            });
        };
        if raw.len() > 1024 {
            return Err(INPUT);
        }
        let pos: Self = serde_json::from_str(raw).map_err(|_| INPUT)?;
        if pos.inbox != root || (pos.incoming.is_none() && pos.outgoing.is_none()) {
            return Err(INPUT);
        }
        if pos
            .outgoing
            .as_deref()
            .is_some_and(|path| path.starts_with(root) || !valid_path(path))
            || pos
                .incoming
                .as_deref()
                .is_some_and(|path| !path.starts_with(root) || !valid_path(path))
        {
            return Err(INPUT);
        }
        Ok(pos)
    }
}

async fn candidates(
    store: &impl Store,
    root: &str,
    pos: &mut Position,
    known: &BTreeMap<String, u64>,
) -> Result<Vec<String>> {
    let mut paths = vec![];
    if let Some(after) = pos.incoming.take() {
        let page = store
            .list(
                root,
                (!after.is_empty()).then_some(after.as_str()),
                READ_BATCH as u64,
            )
            .await?;
        pos.incoming = page.next_cursor;
        paths = page.items;
    }
    if let Some(after) = pos.outgoing.take() {
        let mut rows = known.keys().filter(|s| !s.starts_with(root) && *s > &after);
        paths.extend(rows.by_ref().take(READ_BATCH).cloned());
        if rows.next().is_some() {
            pos.outgoing = paths.last().cloned();
        }
    }
    Ok(paths)
}

pub(super) async fn read(
    store: &impl Store,
    account: &str,
    device: &str,
    known: Vec<(Key, u64)>,
    cursor: Option<&str>,
    now: u64,
) -> Result<Response> {
    if known.len() > MAX_KNOWN {
        return Err(LIMIT);
    }
    if !valid_id(device) || known.iter().any(|(key, _)| !key.valid()) {
        return Err(INPUT);
    }
    let root = prefix(account, device);
    let mut position = Position::load(cursor, &root)?;
    let known: BTreeMap<_, _> = known
        .into_iter()
        .map(|(key, version)| (exchange_key(&key), version))
        .collect();
    let mut items = vec![];
    for path in candidates(store, &root, &mut position, &known).await? {
        let Some(entry) = store.get::<Stored>(&path).await? else {
            continue;
        };
        let Stored::Message(e) = entry.value else {
            continue;
        };
        if e.expires_at <= now || known.get(&path) == Some(&e.version) {
            continue;
        }
        if !e.valid() || exchange_key(&e.key()) != path {
            return Err(UNAVAILABLE);
        }
        if !(on_device(&e.sender, account, device) || on_device(&e.recipient, account, device)) {
            continue;
        }
        if active(store, &e.recipient).await? && active(store, &e.sender).await? {
            items.push(*e);
        }
    }
    let next_cursor = (position.incoming.is_some() || position.outgoing.is_some())
        .then(|| serde_json::to_string(&position))
        .transpose()
        .map_err(|_| UNAVAILABLE)?;
    if items.is_empty() && next_cursor.is_none() {
        return Ok(Response::new(204));
    }
    Ok(Response::json(200, &Page { items, next_cursor }))
}
