//! Keep the opaque Cell CAS version separate from the exchange event count.
use super::{DENIED, LIMIT, UNAVAILABLE};
use cell_sdk::resources::{self, Entry};
use history::{Error, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use th_mailbox::Page;

pub(crate) trait Store {
    async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<Entry<T>>>;
    async fn put<T: Serialize>(
        &self,
        key: &str,
        data: &T,
        previous: Option<&str>,
        ttl: Option<u64>,
    ) -> Result<()>;
    async fn remove(&self, key: &str, version: &str) -> Result<()>;
    async fn list(&self, prefix: &str, after: Option<&str>, count: u64) -> Result<Page<String>>;
}

pub(crate) struct WorkspaceKv;

fn kv() -> Result<resources::Kv> {
    resources::workspace()
        .map(resources::Workspace::kv)
        .map_err(|err| failure(&err))
}

fn failure(error: &resources::Error) -> Error {
    match error.status {
        _ if matches!(error.name.as_str(), "outcome_unknown" | "OUTCOME_UNKNOWN") => UNAVAILABLE,
        401 | 403 => DENIED,
        409 | 412 => Error::new(
            409,
            "mailbox_changed",
            "Reconcile the concurrent operation against the same record.",
        ),
        413 => LIMIT,
        429 => Error::new(
            429,
            "mailbox_throttled",
            "Retry the original mailbox request later.",
        ),
        _ => UNAVAILABLE,
    }
}

impl Store for WorkspaceKv {
    async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<Entry<T>>> {
        crate::workspace_entry(key)
            .await
            .map_err(|err| failure(&err))
    }

    async fn put<T: Serialize>(
        &self,
        key: &str,
        data: &T,
        previous: Option<&str>,
        ttl: Option<u64>,
    ) -> Result<()> {
        let options = resources::SetOptions {
            if_version: previous,
            if_absent: previous.is_none(),
            keep_ttl: ttl.is_some() && previous.is_some(),
            ttl_seconds: ttl.filter(|_| previous.is_none()),
        };
        kv()?
            .set_with(key, data, options)
            .await
            .map(|_| ())
            .map_err(|err| failure(&err))
    }

    async fn remove(&self, key: &str, version: &str) -> Result<()> {
        match kv()?.delete_if_version(key, version).await {
            Ok(_) => Ok(()),
            Err(e) if crate::missing_key(&e) => Ok(()),
            Err(e) => Err(failure(&e)),
        }
    }

    async fn list(&self, prefix: &str, after: Option<&str>, count: u64) -> Result<Page<String>> {
        #[derive(Deserialize)]
        struct Keys {
            items: Vec<Item>,
            next: Option<String>,
        }
        #[derive(Deserialize)]
        struct Item {
            key: String,
        }
        let page: Keys = serde_json::from_value(
            kv()?
                .list(prefix, after, count)
                .await
                .map_err(|err| failure(&err))?,
        )
        .map_err(|_| UNAVAILABLE)?;
        let next_cursor = page.next.filter(|s| !s.is_empty());
        if page.items.len() as u64 > count
            || page.items.iter().any(|i| !i.key.starts_with(prefix))
            || next_cursor
                .as_ref()
                .is_some_and(|s| !s.starts_with(prefix) || Some(s.as_str()) == after)
        {
            return Err(UNAVAILABLE);
        }
        Ok(Page {
            items: page.items.into_iter().map(|i| i.key).collect(),
            next_cursor,
        })
    }
}
