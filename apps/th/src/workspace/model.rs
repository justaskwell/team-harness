//! Disk identities. Keep field order identical to `serde_json`'s sorted maps:
//! v0.2 previews and schedule fingerprints hash the serialized binding.
use super::{PathBuf, Result, Value, conflict, valid_id};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    format: u8,
    pub local_id: String,
    pub mode: String,
}

impl Binding {
    pub fn decode(v: &Value) -> Result<Self> {
        let b: Self = serde_json::from_value(v.clone()).map_err(|_| conflict())?;
        if b.format != 1
            || !valid_id(&b.local_id)
            || !valid_mode(&b.mode, b.connection_id.as_deref())
            || serde_json::to_value(&b)? != *v
        {
            return Err(conflict());
        }
        Ok(b)
    }
}
pub(super) fn valid_mode(mode: &str, id: Option<&str>) -> bool {
    match (mode, id) {
        ("personal", None) => true,
        ("team", Some(id)) => valid_id(id),
        _ => false,
    }
}

#[derive(Clone, PartialEq, Serialize)]
pub struct Registration {
    pub local_id: String,
    pub path: PathBuf,
    pub team: Option<String>,
    pub connection_id: Option<String>,
    pub mode: String,
}
#[derive(Deserialize)]
pub(super) struct IndexEntry {
    pub path: PathBuf,
    pub connection_id: Option<String>,
    pub mode: String,
}

#[derive(Deserialize)]
pub struct TeamConnection {
    pub connection_id: String,
    pub server: String,
    pub workspace_id: String,
    pub account_id: String,
    pub binding_id: String,
    pub application_id: String,
    pub space: String,
    pub role: String,
    // Preserve optional invitation state and extension fields in the identity adapter.
    #[serde(skip)]
    pub record: Value,
}
impl TeamConnection {
    pub fn decode(record: Value) -> Result<Self> {
        let mut c: Self =
            serde_json::from_value(record.clone()).map_err(|_| super::registry::invalid())?;
        if !valid_id(&c.connection_id)
            || [
                &c.server,
                &c.workspace_id,
                &c.account_id,
                &c.binding_id,
                &c.application_id,
                &c.space,
            ]
            .iter()
            .any(|s| s.is_empty() || s.chars().any(char::is_control))
            || !matches!(c.role.as_str(), "owner" | "editor" | "viewer")
        {
            return Err(super::registry::invalid());
        }
        c.record = record;
        Ok(c)
    }
}
