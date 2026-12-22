//! A member-scoped repository. Only the configured official branch can seed a walk.
mod github;
mod smart;
mod walk;

pub use github::{Cell, Repository, Transport};
pub use smart::{advertise, upload};
pub use walk::{Commit, CommitAuthor, checkpoints};

/// Failures have static, public details. Upstream bodies, URLs and tokens stay private.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    pub status: u16,
    pub name: &'static str,
    pub message: &'static str,
}

impl Error {
    #[must_use]
    pub const fn new(status: u16, name: &'static str, message: &'static str) -> Self {
        Self {
            status,
            name,
            message,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub const INPUT: Error = Error::new(
    400,
    "invalid_request",
    "Check the request fields and encoding.",
);
pub const UPSTREAM: Error = Error::new(
    502,
    "upstream_failed",
    "The upstream operation could not be verified.",
);
pub const LIMIT: Error = Error::new(
    413,
    "size_limit",
    "Reduce the publication or transfer size.",
);
pub const CONFIG: Error = Error::new(
    503,
    "configuration_missing",
    "The service configuration is missing or invalid.",
);
pub const CHAIN: Error = Error::new(
    502,
    "incomplete_history",
    "Cannot verify a continuous single-parent history.",
);

#[must_use]
pub fn oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
