//! Store each Cell session separately from the registry and managed releases.
//! The filename binds the session to both the destination and the account.
use super::{
    Error, Result, field, invalid, login_required,
    transport::{Target, valid_secret},
};
use crate::workspace;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

// Release explicitly. A concurrent fork can temporarily inherit a copy
// of the descriptor until exec, even after the parent closes its file.
struct SessionLock(File);
impl Drop for SessionLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) fn key(c: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    for name in [
        "connection_id",
        "server",
        "space",
        "binding_id",
        "application_id",
        "account_id",
        "workspace_id",
    ] {
        hash.update(field(c, name)?);
        hash.update([0]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn unavailable() -> Error {
    Error::new(
        3,
        "CREDENTIAL_STORE_UNAVAILABLE",
        "Check ownership and permissions under ~/.th/credentials (0700 directory, 0600 files). Use a private home without links.",
    )
}

// Loopback fixtures must never look up, persist or overwrite real credentials.
pub(super) fn fixture() -> Result<String> {
    if !cfg!(debug_assertions) {
        return Err(login_required());
    }
    std::env::var("TH_TEST_SESSION")
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or_else(login_required)
}

pub(super) fn read(c: &Value) -> Result<String> {
    if Target::pinned(c)?.local {
        return fixture();
    }
    SessionFile::at(&workspace::home()?, c, false)?.read()
}

pub(super) fn store(c: &Value, token: &str) -> Result<()> {
    if Target::pinned(c)?.local {
        return Ok(());
    }
    SessionFile::at(&workspace::home()?, c, true)?.store(token)
}

pub(super) fn clear(c: &Value, token: &str) -> Result<()> {
    if Target::pinned(c)?.local {
        return Ok(());
    }
    SessionFile::at(&workspace::home()?, c, false)?.clear(token)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    session_token: String,
}

struct SessionFile<'a> {
    directory: PathBuf,
    path: PathBuf,
    binding: &'a str,
}

fn owned(meta: &fs::Metadata) -> bool {
    meta.uid() == rustix::process::geteuid().as_raw()
}

fn check_directory(path: &Path, private: bool, create: bool) -> Result<()> {
    if create
        && let Err(e) = fs::DirBuilder::new().mode(0o700).create(path)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(unavailable());
    }
    let meta = path.symlink_metadata().map_err(|e| {
        if !create && e.kind() == ErrorKind::NotFound {
            login_required()
        } else {
            unavailable()
        }
    })?;
    // Older installations may have a readable root, but nobody else may
    // replace its children. The session directory is always owner-only.
    if !owned(&meta)
        || !meta.is_dir()
        || meta.mode() & 0o022 != 0
        || (private && meta.mode() & 0o7777 != 0o700)
    {
        return Err(unavailable());
    }
    Ok(())
}

impl<'a> SessionFile<'a> {
    fn at(home: &Path, c: &'a Value, create: bool) -> Result<Self> {
        let filename = format!("{}.json", key(c)?);
        let root = home.join(".th");
        let directory = root.join("credentials");
        check_directory(&root, false, create)?;
        check_directory(&directory, true, create)?;
        Ok(Self {
            path: directory.join(filename),
            directory,
            binding: field(c, "binding_id")?,
        })
    }

    fn validate(&self, token: &str) -> Result<()> {
        if !token
            .split_once('.')
            .is_some_and(|(id, value)| id == self.binding && valid_secret(value))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn open(&self) -> Result<Option<File>> {
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits().cast_signed())
            .open(&self.path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(unavailable()),
        };
        let meta = file.metadata().map_err(|_| unavailable())?;
        if !owned(&meta) || !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o7777 != 0o600 {
            return Err(unavailable());
        }
        Ok(Some(file))
    }

    fn read(&self) -> Result<String> {
        let file = self.open()?.ok_or_else(login_required)?;
        let mut data = Vec::new();
        file.take(4097)
            .read_to_end(&mut data)
            .map_err(|_| unavailable())?;
        if data.len() > 4096 {
            return Err(invalid());
        }
        let session: Session = serde_json::from_slice(&data).map_err(|_| invalid())?;
        self.validate(&session.session_token)?;
        Ok(session.session_token)
    }

    fn lock(&self) -> Result<SessionLock> {
        let dir = File::open(&self.directory).map_err(|_| unavailable())?;
        dir.try_lock()
            .map_err(|_| Error::new(4, "BUSY", "Another process is updating the local session."))?;
        Ok(SessionLock(dir))
    }

    fn store(&self, token: &str) -> Result<()> {
        self.validate(token)?;
        let _lock = self.lock()?;
        self.open()?;
        let data = serde_json::to_vec(&Session {
            session_token: token.to_owned(),
        })
        .map_err(|_| invalid())?;
        workspace::write(&self.path, &data).map_err(|_| unavailable())
    }

    fn clear(&self, token: &str) -> Result<()> {
        // Remote revocation can take long enough for another login to finish.
        // Leave any replacement session intact.
        let dir = self.lock()?;
        match self.read() {
            Err(e) if e.code == "LOGIN_REQUIRED" => return Ok(()),
            Ok(saved) if saved == token => (),
            _ => return Err(unavailable()),
        }
        fs::remove_file(&self.path)
            .and_then(|()| dir.0.sync_all())
            .map_err(|_| unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use std::os::unix::fs::{PermissionsExt, symlink};

    fn connection() -> Value {
        json!({"server":"https://example.test/","connection_id":"c1","account_id":"a",
            "workspace_id":"w","application_id":"app","binding_id":"b","space":"s"})
    }

    #[test]
    fn credential_key_requires_every_identity_component() {
        let mut saved = connection();
        let expected = key(&saved).unwrap();
        for name in [
            "server",
            "connection_id",
            "workspace_id",
            "account_id",
            "application_id",
            "binding_id",
            "space",
        ] {
            let mut changed = saved.clone();
            changed[name] = json!("changed");
            assert_ne!(key(&changed).unwrap(), expected);
        }
        saved["role"] = json!("viewer");
        assert_eq!(key(&saved).unwrap(), expected);
    }

    #[test]
    fn sessions_are_private_atomic_and_isolated_across_logins() {
        let home = tempfile::tempdir().unwrap();
        let a = connection();
        let mut b = a.clone();
        b["account_id"] = json!("second");
        assert!(matches!(SessionFile::at(home.path(),&a,false),Err(e) if e.code=="LOGIN_REQUIRED"));
        assert!(!home.path().join(".th").exists());
        let first = SessionFile::at(home.path(), &a, true).unwrap();
        first.store("b.initial").unwrap();
        assert_eq!(first.directory.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(first.path.metadata().unwrap().mode() & 0o777, 0o600);
        let prior = first.open().unwrap().unwrap();
        let second = SessionFile::at(home.path(), &b, true).unwrap();
        assert_eq!(second.read().unwrap_err().code, "LOGIN_REQUIRED");
        second.store("b.second").unwrap();
        assert!(first.store("another.wrong").is_err());
        assert_eq!(first.read().unwrap(), "b.initial");
        first.store("b.fresh").unwrap();
        assert_ne!(
            prior.metadata().unwrap().ino(),
            first.path.metadata().unwrap().ino()
        );
        assert!(first.clear("b.initial").is_err());
        let reopened = SessionFile::at(home.path(), &a, false).unwrap();
        assert_eq!(reopened.read().unwrap(), "b.fresh");
        reopened.clear("b.fresh").unwrap();
        assert!(!first.path.exists());
        assert_eq!(second.read().unwrap(), "b.second");
        assert_eq!(fs::read_dir(first.directory).unwrap().count(), 1);
    }

    #[test]
    fn unsafe_or_invalid_sessions_never_leak_and_links_are_never_followed() {
        let home = tempfile::tempdir().unwrap();
        let c = connection();
        let f = SessionFile::at(home.path(), &c, true).unwrap();
        f.store("b.example").unwrap();
        let refuse = || {
            assert_eq!(f.read().unwrap_err().code, "CREDENTIAL_STORE_UNAVAILABLE");
            assert!(f.store("b.new").is_err());
            assert!(f.clear("b.example").is_err());
        };
        fs::set_permissions(&f.path, fs::Permissions::from_mode(0o644)).unwrap();
        refuse();
        fs::set_permissions(&f.path, fs::Permissions::from_mode(0o600)).unwrap();
        let other = home.path().join("copy");
        fs::hard_link(&f.path, &other).unwrap();
        refuse();
        fs::remove_file(&f.path).unwrap();
        symlink(&other, &f.path).unwrap();
        refuse();
        assert!(f.path.is_symlink());
        fs::remove_file(&f.path).unwrap();
        fs::rename(other, &f.path).unwrap();
        for content in [
            r#"{"session_token":"foreign.private-data"}"#.to_owned(),
            "private-data".into(),
            "private-data".repeat(400),
        ] {
            fs::write(&f.path, content).unwrap();
            let err = f.read().unwrap_err();
            assert_eq!(err.code, "INVALID_IDENTITY_DATA");
            assert!(!err.response().to_string().contains("private-data"));
        }
    }

    #[test]
    fn refuse_unsafe_session_directories_for_both_read_and_write() {
        let home = tempfile::tempdir().unwrap();
        let c = connection();
        let dir = home.path().join(".th");
        let credentials = dir.join("credentials");
        let other = tempfile::tempdir().unwrap();
        let refuse = || {
            for create in [false, true] {
                assert!(
                    matches!(SessionFile::at(home.path(),&c,create),Err(e) if e.code=="CREDENTIAL_STORE_UNAVAILABLE")
                );
            }
        };
        symlink(other.path(), &dir).unwrap();
        refuse();
        fs::remove_file(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        refuse();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        symlink(other.path(), &credentials).unwrap();
        refuse();
        fs::remove_file(&credentials).unwrap();
        fs::create_dir(&credentials).unwrap();
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o755)).unwrap();
        refuse();
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    }
}
