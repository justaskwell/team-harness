//! Saved approvals are local to one checkout or connection. Callers hold the
//! checkout operation lock or the connection directory lock through application.
use crate::{Error, Result, Workspace, workspace};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub operation: String,
    scope: String,
    pub operation_id: String,
    pub data: Value,
}

fn invalid() -> Error {
    Error::new(
        4,
        "INVALID_REVIEW",
        "Review unavailable, unsafe, changed or already used. Check the outcome before creating another review.",
    )
}

pub fn check(path: &Path, dir: bool) -> Result<()> {
    let m = path.symlink_metadata().map_err(|_| invalid())?;
    let valid = if dir {
        m.is_dir() && m.mode() & 0o777 == 0o700
    } else {
        m.is_file() && m.nlink() == 1 && m.mode() & 0o777 == 0o600
    };
    if !valid || m.uid() != rustix::process::geteuid().as_raw() {
        return Err(invalid());
    }
    Ok(())
}

fn directory(path: &Path, create: bool) -> Result<()> {
    if create {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => File::open(path.parent().ok_or_else(invalid)?)?.sync_all()?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    check(path, true)
}

pub struct Store {
    pub path: PathBuf,
    scope: String,
    guard: Option<File>,
}
impl Store {
    pub fn connection(id: &str, create: bool) -> Result<Self> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(invalid());
        }
        let root = workspace::home()?.join(".th");
        let base = root.join("reviews");
        let path = base.join(id);
        directory(&base, create)?;
        directory(&path, create)?;
        let guard = File::open(&path)?;
        guard
            .try_lock()
            .map_err(|_| Error::new(4, "BUSY", "Connection reviews are in use."))?;
        Ok(Self {
            path,
            scope: format!("connection:{id}"),
            guard: Some(guard),
        })
    }
    pub fn checkout(w: &Workspace, create: bool) -> Result<Self> {
        let root = w.root.join(workspace::STATE);
        let path = root.join("reviews");
        directory(&path, create)?;
        let id = w.binding["local_id"].as_str().ok_or_else(invalid)?;
        Ok(Self {
            path,
            scope: format!("checkout:{id}"),
            guard: None,
        })
    }
    fn file(&self, id: &str) -> Result<PathBuf> {
        if id.len() != 66
            || !id
                .strip_prefix("r_")
                .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid());
        }
        Ok(self.path.join(format!("{id}.json")))
    }
    pub fn save(&self, op: &str, data: &Value) -> Result<String> {
        let review = Review {
            operation: op.into(),
            scope: self.scope.clone(),
            operation_id: Uuid::new_v4().to_string(),
            data: data.clone(),
        };
        let bytes = serde_json::to_vec(&review)?;
        let id = format!("r_{:x}", Sha256::digest(&bytes));
        workspace::write(&self.file(&id)?, &bytes)?;
        Ok(id)
    }
    pub fn read(&self, id: &str) -> Result<Review> {
        let p = self.file(id)?;
        check(&p, false)?;
        let bytes = fs::read(p)?;
        let review: Review = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if review.scope != self.scope
            || format!("r_{:x}", Sha256::digest(&bytes)) != id
            || Uuid::parse_str(&review.operation_id).is_err()
            || !review.data.is_object()
            || !matches!(
                (self.guard.is_some(), review.operation.as_str()),
                (true, "member.leave" | "member.remove" | "member.revoke")
                    | (false, "schedule.enable" | "schedule.run")
            )
        {
            return Err(invalid());
        }
        Ok(review)
    }
    pub fn load(&self, op: &str, id: &str) -> Result<Review> {
        let review = self.read(id)?;
        if review.operation != op {
            return Err(invalid());
        }
        Ok(review)
    }
    pub fn consume(&self, op: &str, id: &str) -> Result<()> {
        self.load(op, id)?;
        fs::remove_file(self.file(id)?)?;
        File::open(&self.path)?.sync_all()?;
        Ok(())
    }
    pub fn submit(&self, op: &str, id: &str) -> Result<PathBuf> {
        let review = self.load(op, id)?;
        let pending = self.path.join(format!("{}.pending", review.operation_id));
        fs::rename(self.file(id)?, &pending)?;
        File::open(&self.path)?.sync_all()?;
        Ok(pending)
    }
}

pub fn save(w: &Workspace, op: &str, data: &Value) -> Result<String> {
    Store::checkout(w, true)?.save(op, data)
}
pub fn load(w: &Workspace, op: &str, id: &str) -> Result<Value> {
    Ok(Store::checkout(w, false)?.load(op, id)?.data)
}
pub fn consume(w: &Workspace, op: &str, id: &str) -> Result<()> {
    Store::checkout(w, false)?.consume(op, id)
}
