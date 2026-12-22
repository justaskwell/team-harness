//! The authenticated wire format shared by th and the Cell service.
//! Each snapshot uses a fresh data key. The server wraps that key separately.
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::AeadInPlace};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::{Zeroize, Zeroizing};

const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const KEY_LEN: usize = 32;
pub const MAX_TABLE_BYTES: usize = 36 * 1024;
pub const MAX_ENTRIES: usize = 128;
pub const MAX_VALUE_BYTES: usize = 32 * 1024;

/// Retain the same id on rotation. A replacement after deletion requires a new id.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub value: String,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

pub type Entries = BTreeMap<String, Entry>;

/// Errors contain no input, including malformed JSON, key material or values.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    TooLarge,
    Unavailable,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "Invalid team Secrets data.",
            Self::TooLarge => "The team Secrets table exceeds its size limit.",
            Self::Unavailable => "Cannot create a team Secrets key or nonce.",
        })
    }
}
impl std::error::Error for Error {}

#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.as_bytes()[0].is_ascii_digit()
        && name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
        && !matches!(
            name,
            "PATH"
                | "HOME"
                | "USER"
                | "LANG"
                | "TMPDIR"
                | "TZ"
                | "GH_PROMPT_DISABLED"
                | "GH_NO_UPDATE_NOTIFIER"
                | "GIT_ASKPASS"
                | "GIT_EDITOR"
                | "GIT_SEQUENCE_EDITOR"
                | "GIT_EXEC_PATH"
                | "GIT_SSH"
                | "GIT_SSH_COMMAND"
                | "GIT_TERMINAL_PROMPT"
                | "SHELL"
                | "PWD"
                | "OLDPWD"
                | "ENV"
                | "BASH_ENV"
                | "IFS"
                | "CDPATH"
                | "BASHOPTS"
                | "SHELLOPTS"
                | "NODE_OPTIONS"
                | "NODE_PATH"
                | "PYTHONPATH"
                | "PYTHONHOME"
                | "PYTHONSTARTUP"
                | "RUBYOPT"
                | "RUBYLIB"
                | "PERL5OPT"
                | "PERL5LIB"
                | "ZDOTDIR"
        )
        && ![
            "TH_",
            "LC_",
            "LD_",
            "DYLD_",
            "GIT_CONFIG",
            "GIT_TRACE",
            "BASH_FUNC_",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

#[must_use]
pub fn valid_value(value: &str) -> bool {
    value.len() <= MAX_VALUE_BYTES && !value.contains('\0')
}

/// # Errors
/// Fails if the platform random source is unavailable.
pub fn new_id() -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn check(entries: &Entries) -> Result<(), Error> {
    if entries.len() > MAX_ENTRIES {
        return Err(Error::TooLarge);
    }
    let mut ids = BTreeSet::new();
    for (name, entry) in entries {
        if !valid_name(name)
            || !valid_value(&entry.value)
            || entry.id.is_empty()
            || entry.id.len() > 128
            || !entry
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || !ids.insert(&entry.id)
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

fn cipher(key: &str) -> Result<Aes256Gcm, Error> {
    let mut bytes = Zeroizing::new([0; KEY_LEN]);
    if STANDARD
        .decode_slice(key, &mut *bytes)
        .map_err(|_| Error::Invalid)?
        != KEY_LEN
    {
        return Err(Error::Invalid);
    }
    Aes256Gcm::new_from_slice(&*bytes).map_err(|_| Error::Invalid)
}

fn encrypt(key: &str, aad: &[u8], bytes: &mut Vec<u8>) -> Result<String, Error> {
    let mut nonce = [0; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
    cipher(key)?
        .encrypt_in_place((&nonce).into(), aad, bytes)
        .map_err(|_| Error::Invalid)?;
    bytes.extend_from_slice(&nonce);
    Ok(STANDARD.encode(bytes))
}

fn decrypt(key: &str, aad: &[u8], encoded: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
    if encoded.len() > (MAX_TABLE_BYTES + TAG_LEN + NONCE_LEN).div_ceil(3) * 4 {
        return Err(Error::TooLarge);
    }
    let mut bytes = Zeroizing::new(STANDARD.decode(encoded).map_err(|_| Error::Invalid)?);
    if bytes.len() > MAX_TABLE_BYTES + TAG_LEN + NONCE_LEN {
        return Err(Error::TooLarge);
    }
    if bytes.len() < TAG_LEN + NONCE_LEN {
        return Err(Error::Invalid);
    }
    let len = bytes.len() - NONCE_LEN;
    let nonce = *Nonce::from_slice(&bytes[len..]);
    bytes.truncate(len);
    cipher(key)?
        .decrypt_in_place(&nonce, aad, &mut *bytes)
        .map_err(|_| Error::Invalid)?;
    Ok(bytes)
}

fn context(workspace: &str, revision: &str) -> Result<Vec<u8>, Error> {
    if workspace.is_empty() || revision.is_empty() {
        return Err(Error::Invalid);
    }
    serde_json::to_vec(&("th/table/v1", workspace, revision)).map_err(|_| Error::Invalid)
}

/// Seal an entire team table and return (snapshot, data key) as standard Base64.
/// # Errors
/// Malformed or oversized tables and random-source failures prevent sealing.
pub fn seal(workspace: &str, revision: &str, entries: &Entries) -> Result<(String, String), Error> {
    check(entries)?;
    let aad = context(workspace, revision)?;
    // Serialize pairs so a malformed snapshot cannot silently replace a duplicate name.
    let mut bytes = Zeroizing::new(vec![0; MAX_TABLE_BYTES + TAG_LEN + NONCE_LEN]);
    let mut output = &mut bytes[..MAX_TABLE_BYTES];
    serde_json::to_writer(&mut output, &entries.iter().collect::<Vec<_>>())
        .map_err(|_| Error::TooLarge)?;
    let len = MAX_TABLE_BYTES - output.len();
    bytes.truncate(len);
    let mut raw = Zeroizing::new([0; KEY_LEN]);
    getrandom::fill(&mut *raw).map_err(|_| Error::Unavailable)?;
    let mut key = Zeroizing::new(STANDARD.encode(raw.as_slice()));
    let snapshot = encrypt(&key, &aad, &mut bytes)?;
    Ok((snapshot, std::mem::take(&mut *key)))
}

/// Authenticate a team snapshot before returning any entries.
/// # Errors
/// Any mismatched workspace, revision, key, damaged bytes or invalid entry rejects the table.
pub fn open(workspace: &str, revision: &str, snapshot: &str, key: &str) -> Result<Entries, Error> {
    let bytes = decrypt(key, &context(workspace, revision)?, snapshot)?;
    let pairs: Vec<(String, Entry)> = serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
    let mut entries = Entries::new();
    for (name, entry) in pairs {
        if entries.insert(name, entry).is_some() {
            return Err(Error::Invalid);
        }
    }
    check(&entries)?;
    Ok(entries)
}

/// Bind the service's key envelope to the exact server metadata for this revision.
/// # Errors
/// Fails on invalid keys or random-source failures.
pub fn wrap_key(key: &str, kek: &str, metadata: &[u8]) -> Result<String, Error> {
    cipher(key)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(key.len() + TAG_LEN + NONCE_LEN));
    bytes.extend_from_slice(key.as_bytes());
    encrypt(kek, &[b"th/envelope/v1", metadata].concat(), &mut bytes)
}

/// # Errors
/// Only return a valid key from an authenticated envelope with matching metadata.
pub fn unwrap_key(envelope: &str, kek: &str, metadata: &[u8]) -> Result<Zeroizing<String>, Error> {
    let bytes = decrypt(kek, &[b"th/envelope/v1", metadata].concat(), envelope)?;
    let key = std::str::from_utf8(&bytes).map_err(|_| Error::Invalid)?;
    cipher(key)?;
    Ok(Zeroizing::new(key.to_owned()))
}

#[cfg(test)]
mod tests;
