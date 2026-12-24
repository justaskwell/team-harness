//! One private cache shared by all checkouts of a signed-in team. Prepare a
//! complete pair before a conditional rename. Never hold a lock across HTTP.
use super::{Error, Result, Table, denied, invalid, keyring::Vault, wire::Delivery};
use crate::{identity, workspace};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind, os::unix::fs::MetadataExt, path::PathBuf};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Cache {
    generation: String,
    attempt: String,
    pub status: String,
    pub role: String,
    pub checked_at: String,
    pub revision: String,
    pub declarations: Vec<String>,
    pub missing: Vec<String>,
    snapshot: String,
}

pub(super) struct Slot<'a> {
    c: &'a Value,
    id: String,
    dir: PathBuf,
    local: bool,
}

fn random() -> String {
    Uuid::new_v4().simple().to_string()
}

fn unavailable() -> Error {
    Error::new(
        3,
        "SECRETS_NOT_READY",
        "Run th sync in a registered team workspace to obtain a complete team copy.",
    )
}
fn changed() -> Error {
    Error::new(
        4,
        "SECRETS_CHANGED",
        "Local access changed during this operation. Check th secret list and sync again.",
    )
}

impl<'a> Slot<'a> {
    pub fn for_team(c: &'a Value) -> Result<Self> {
        let (id, local) = identity::cache_identity(c)?;
        let root = workspace::home()?.join(".th");
        let dir = root.join("secrets");
        workspace::directory(&root, false)?;
        workspace::directory(&dir, false)?;
        if dir.try_exists()? && dir.symlink_metadata()?.mode() & 0o7777 != 0o700 {
            return Err(invalid());
        }
        Ok(Self { c, id, dir, local })
    }
    fn vault(&self) -> Vault {
        Vault {
            #[cfg(debug_assertions)]
            dir: self.dir.clone(),
            local: self.local,
        }
    }
    fn path(&self) -> PathBuf {
        self.dir.join(format!("{}.json", self.id))
    }
    fn raw(&self) -> Result<Option<Vec<u8>>> {
        let path = self.path();
        match path.symlink_metadata() {
            Ok(m)
                if m.is_file()
                    && m.nlink() == 1
                    && m.mode() & 0o7777 == 0o600
                    && m.uid() == rustix::process::geteuid().as_raw()
                    && m.len() <= 1024 * 1024 =>
            {
                Ok(Some(fs::read(path)?))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            _ => Err(invalid()),
        }
    }
    fn prepare(&self) -> Result<()> {
        workspace::directory(self.dir.parent().ok_or_else(invalid)?, true)?;
        workspace::directory(&self.dir, true)?;
        if self.dir.symlink_metadata()?.mode() & 0o7777 != 0o700 {
            return Err(invalid());
        }
        Ok(())
    }
    fn lock(&self) -> Result<fs::File> {
        self.prepare()?;
        let path = self.dir.join(format!("{}.lock", self.id));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match workspace::lock(&path) {
                Err(e) if e.code == "BUSY" && std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                outcome => return outcome,
            }
        }
    }
    pub fn read(&self) -> Result<Cache> {
        let raw = self.raw()?.ok_or_else(unavailable)?;
        let cache: Cache = serde_json::from_slice(&raw).map_err(|_| invalid())?;
        if ![&cache.attempt, &cache.generation]
            .iter()
            .all(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid());
        }
        Ok(cache)
    }
    fn item(&self, cache: &Cache) -> String {
        format!("{}.{}.{}", self.id, cache.generation, cache.attempt)
    }
    pub fn load(&self, cache: &Cache) -> Result<Table> {
        if cache.status != "ready" || !matches!(cache.role.as_str(), "owner" | "editor") {
            return Err(match cache.status.as_str() {
                "suspended" | "signed_out" => super::sign_in(),
                "viewer" | "denied" => denied(),
                _ => unavailable(),
            });
        }
        let key = self.vault().read(&self.item(cache))?;
        let entries = th_secrets::open(
            self.c["workspace_id"].as_str().ok_or_else(invalid)?,
            &cache.revision,
            &cache.snapshot,
            &key,
        )
        .map_err(|_| invalid())?;
        if self.read()?.attempt != cache.attempt {
            return Err(changed());
        }
        Ok(Table {
            entries,
            revision: cache.revision.clone(),
            team: self.c["alias"].as_str().ok_or_else(invalid)?.to_owned(),
            binding: format!("{}.{}", self.id, cache.generation),
            checked_at: cache.checked_at.clone(),
        })
    }
    pub fn baseline(&self, login: bool) -> Result<Option<Vec<u8>>> {
        let raw = self.raw()?;
        let Some(old) = raw
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Cache>(bytes).ok())
            .filter(|old| matches!(old.status.as_str(), "signed_out" | "suspended"))
        else {
            return Ok(raw);
        };
        if !login {
            return Err(super::sign_in());
        }
        // Login already verified this account. If delivery or key storage
        // fails, allow sync to finish later without granting local access.
        let pending = Cache {
            generation: old.generation,
            attempt: random(),
            status: "unavailable".into(),
            ..Cache::default()
        };
        self.replace(raw.as_deref(), &pending).map(Some)
    }
    fn replace(&self, baseline: Option<&[u8]>, cache: &Cache) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(cache)?;
        let _guard = self.lock()?;
        if self.raw()?.as_deref() != baseline {
            return Err(changed());
        }
        workspace::write(&self.path(), &bytes)?;
        Ok(bytes)
    }
    pub fn disable(&self, status: &str) -> Result<()> {
        let guard = self.lock()?;
        let old = self.read().ok();
        // A delayed membership response must never clear an explicit logout.
        if let Some(prev) = &old
            && status != "signed_out"
            && (prev.status == "signed_out"
                || prev.status == status
                || (matches!(prev.status.as_str(), "viewer" | "denied") && status == "suspended"))
        {
            return Ok(());
        }
        let cache = Cache {
            status: status.to_owned(),
            generation: if status == "suspended" {
                old.as_ref().map_or_else(random, |c| c.generation.clone())
            } else {
                random()
            },
            role: if status == "viewer" {
                "viewer".to_owned()
            } else {
                String::new()
            },
            attempt: random(),
            ..Cache::default()
        };
        workspace::write(&self.path(), &serde_json::to_vec(&cache)?)?;
        drop(guard);
        self.cleanup(old.as_ref());
        Ok(())
    }
    fn cleanup(&self, old: Option<&Cache>) {
        if let Some(prev) = old
            && prev.status == "ready"
        {
            self.vault().remove(&self.item(prev));
        }
    }
    pub fn install(&self, baseline: Option<&[u8]>, delivery: &Delivery) -> Result<Value> {
        self.prepare()?;
        let viewer = delivery.role == "viewer";
        let old = self.read().ok();
        let status = if viewer { "viewer" } else { "ready" };
        let cache = Cache {
            generation: old
                .as_ref()
                .filter(|p| !viewer && matches!(p.status.as_str(), "ready" | "unavailable"))
                .map_or_else(random, |p| p.generation.clone()),
            status: status.to_owned(),
            role: delivery.role.clone(),
            revision: delivery.revision.clone(),
            checked_at: chrono::Utc::now().to_rfc3339(),
            attempt: random(),
            declarations: delivery.declarations.clone(),
            missing: delivery.missing.clone(),
            snapshot: delivery.snapshot.clone().unwrap_or_default(),
        };
        let item = self.item(&cache);
        let vault = self.vault();
        if !viewer {
            let key = delivery.key.as_deref().ok_or_else(invalid)?;
            vault.store(&item, key)?;
            if !vault.read(&item).is_ok_and(|k| *k == key) {
                vault.remove(&item);
                return Err(super::keyring::locked());
            }
        }
        if let Err(e) = self.replace(baseline, &cache) {
            // An fsync error after rename does not prove that the swap failed.
            if !viewer && !self.read().is_ok_and(|c| c.attempt == cache.attempt) {
                vault.remove(&item);
            }
            return Err(e);
        }
        self.cleanup(old.as_ref());
        Ok(json!({"status":status,"revision":cache.revision,"checked_at":cache.checked_at}))
    }
}
