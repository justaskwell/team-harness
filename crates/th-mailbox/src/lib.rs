//! The native mailbox carries public profiles and bounded exchanges. Thread IDs,
//! paths, runtime settings, session material and local grant details stay local.
use serde::{Deserialize, Serialize};

pub const MAX_TEXT: usize = 8 * 1024;
pub const TTL_SECS: u64 = 7 * 24 * 60 * 60;
pub const MAX_KNOWN: usize = 256;
pub const READ_BATCH: usize = 3;
pub const READ_SCAN: usize = 24;

#[must_use]
pub fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|value| !value.is_nil() && value.to_string() == id)
}

fn label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.contains(char::is_control)
}

fn message(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= MAX_TEXT
        && !value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub account_id: String,
    pub device_id: String,
    pub peer_id: String,
    pub revision: String,
    pub name: String,
    pub charter: String,
    pub project: String,
}

impl Profile {
    #[must_use]
    pub fn valid(&self) -> bool {
        valid_id(&self.peer_id)
            && valid_id(&self.device_id)
            && valid_id(&self.revision)
            && label(&self.account_id, 128)
            && label(&self.name, 128)
            && !self.name.starts_with('-')
            && !self.name.contains(char::is_whitespace)
            && uuid::Uuid::parse_str(&self.name).is_err()
            && label(&self.charter, 1024)
            && label(&self.project, 255)
            && !self.project.contains(['/', '\\'])
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub text: String,
    pub outcome: String,
}

impl Reply {
    #[must_use]
    pub fn valid(&self) -> bool {
        message(&self.text) && matches!(self.outcome.as_str(), "answered" | "blocked" | "declined")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Two directional receipts, cancellation and retirement are independent evidence"
)]
pub struct Exchange {
    pub request_id: String,
    pub sender: Profile,
    pub recipient: Profile,
    pub kind: String,
    pub text: String,
    pub expires_at: u64,
    pub version: u64,
    pub received: bool,
    pub reply: Option<Reply>,
    pub reply_received: bool,
    pub cancelled: bool,
    /// Projected only for known exchanges. Retirement disables future wakes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retired: bool,
}

impl Exchange {
    #[must_use]
    pub fn same_request(&self, other: &Self) -> bool {
        self.request_id == other.request_id
            && self.sender == other.sender
            && self.recipient == other.recipient
            && self.kind == other.kind
            && self.text == other.text
            && self.expires_at == other.expires_at
    }

    #[must_use]
    pub fn valid(&self) -> bool {
        valid_id(&self.request_id)
            && self.sender.valid()
            && self.recipient.valid()
            && self.sender.peer_id != self.recipient.peer_id
            && message(&self.text)
            && matches!(self.kind.as_str(), "ask" | "tell")
            && self
                .reply
                .as_ref()
                .is_none_or(|r| self.kind == "ask" && self.received && r.valid())
            && (!self.reply_received || self.reply.is_some() || self.retired)
    }

    #[must_use]
    pub fn original(&self) -> Self {
        Self {
            request_id: self.request_id.clone(),
            sender: self.sender.clone(),
            recipient: self.recipient.clone(),
            kind: self.kind.clone(),
            text: self.text.clone(),
            expires_at: self.expires_at,
            version: 0,
            received: false,
            reply: None,
            reply_received: false,
            cancelled: false,
            retired: false,
        }
    }

    #[must_use]
    pub fn key(&self) -> Key {
        Key {
            request_id: self.request_id.clone(),
            sender_id: self.sender.peer_id.clone(),
            destination: self.recipient.device_id.clone(),
            recipient_account: self.recipient.account_id.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub request_id: String,
    pub sender_id: String,
    pub destination: String,
    pub recipient_account: String,
}

impl Key {
    #[must_use]
    pub fn valid(&self) -> bool {
        valid_id(&self.request_id)
            && valid_id(&self.sender_id)
            && valid_id(&self.destination)
            && label(&self.recipient_account, 128)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub account_id: String,
    pub workspace_id: String,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Find {
        cursor: Option<String>,
    },
    VerifyName {
        profile: Profile,
    },
    CheckPair {
        sender: Box<Profile>,
        recipient: Box<Profile>,
    },
    Register {
        profile: Profile,
    },
    Unregister {
        profile: Profile,
    },
    Send {
        exchange: Box<Exchange>,
    },
    WithdrawPending {
        attempt: Withdrawal,
    },
    Read {
        device_id: String,
        known: Vec<Known>,
        cursor: Option<String>,
    },
    Update {
        key: Key,
        device_id: String,
        change: Change,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Check,
    Reply { reply: Reply },
    Cancel,
    Ack { is_reply: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page<T = Exchange> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// Known records are compact on the wire. An inbound record needs no
/// destination hint. The original digest binds the exact profiles and input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known(
    pub String,
    pub u64,
    pub Option<String>,
    pub bool,
    pub String,
);

/// A retired registration can never initiate a new handoff. Return just the
/// evidence for a known request, plus an existing answer only to its active
/// original sender. The recipient already owns its answer locally.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terminal {
    pub request_id: String,
    pub digest: String,
    pub version: u64,
    pub received: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<Reply>,
    pub reply_received: bool,
    pub cancelled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadPage {
    pub items: Vec<Exchange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<Terminal>,
    pub next_cursor: Option<String>,
}

/// An uncertain write can be withdrawn without disclosing its original text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Withdrawal {
    pub key: Key,
    pub device_id: String,
    pub expires_at: u64,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Stored {
    Message(Box<Exchange>),
    Withdrawn(Withdrawal),
}
