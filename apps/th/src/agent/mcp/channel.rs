//! Session-local diagnostic for Claude's official Channels transport.
//! The notification is the sole source of the challenge. Even a matching
//! receipt establishes neither the host's identity nor a new native turn.
use super::Arguments;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(120);
const START: &str = "th_channel_check";
const RECEIPT: &str = "th_channel_receipt";
const STATUS: &str = "th_channel_status";

pub(super) fn tools() -> Value {
    let empty = json!({"type":"object","properties":{},"additionalProperties":false});
    json!([
        {"name":START,"description":"Only on explicit request, emit one synthetic channel check on this connection. May start a model turn. Do not retry.",
            "_meta":{"anthropic/requiresUserInteraction":true},
            "inputSchema":empty},
        {"name":RECEIPT,"description":"Return only the challenge from this server's live channel notification once. Grants no access.",
            "inputSchema":{"type":"object","properties":{"challenge":{"type":"string","format":"uuid"}},"required":["challenge"],"additionalProperties":false}},
        {"name":STATUS,"description":"Inspect this connection's check without emitting any event.",
            "inputSchema":empty,"annotations":{"readOnlyHint":true}}
    ])
}

pub(in crate::agent) enum Check {
    Idle,
    Pending {
        challenge: String,
        deadline: Instant,
    },
    Observed,
    Expired,
}

impl Check {
    pub(super) fn call(
        &mut self,
        name: &str,
        args: Arguments,
        now: Instant,
        event: &mut Option<Value>,
    ) -> Option<Value> {
        if matches!(self, Self::Pending{deadline,..} if now >= *deadline) {
            *self = Self::Expired;
        }
        match (name, args) {
            (START, Arguments::Empty {}) if matches!(self, Self::Idle) => {
                let challenge = uuid::Uuid::new_v4().to_string();
                *event = Some(json!({
                    "jsonrpc":"2.0","method":"notifications/claude/channel",
                    "params":{"content":"Synthetic Team Harness channel check. Return this event's challenge once with th_channel_receipt on the same server.",
                    "meta":{"challenge":challenge}}
                }));
                *self = Self::Pending {
                    challenge,
                    deadline: now + WINDOW,
                };
            }
            (RECEIPT, Arguments::Receipt { challenge }) if matches!(self, Self::Pending{challenge: expected,..} if *expected == challenge) =>
            {
                *self = Self::Observed;
            }
            (STATUS, Arguments::Empty {}) => {}
            _ => return None,
        }
        let state = match self {
            Self::Idle => "idle",
            Self::Pending { .. } => "pending",
            Self::Observed => "receipt_observed",
            Self::Expired => "expired",
        };
        Some(json!({"state":state,"window_seconds":WINDOW.as_secs(),
            "verified_identity":false,"authorized":false,"delivery":"blocked"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_event_expires_without_retry_or_authorization() {
        let now = Instant::now();
        let mut check = Check::Idle;
        let mut event = None;
        check
            .call(START, Arguments::Empty {}, now, &mut event)
            .unwrap();
        let value = event.take().unwrap();
        let token = value["params"]["meta"]["challenge"].as_str().unwrap();
        let receipt = || Arguments::Receipt {
            challenge: token.to_owned(),
        };
        let boundary = now + WINDOW;
        assert!(
            check
                .call(RECEIPT, receipt(), boundary, &mut event)
                .is_none()
        );
        assert!(
            check
                .call(START, Arguments::Empty {}, boundary, &mut event)
                .is_none()
        );
        let report = check
            .call(STATUS, Arguments::Empty {}, boundary, &mut event)
            .unwrap();
        assert_eq!(report["state"], "expired");
        assert_eq!(report["authorized"], false);
        assert!(event.is_none());
    }

    #[test]
    fn challenges_never_cross_sessions_or_survive_restart() {
        let now = Instant::now();
        let mut event = None;
        let mut original = Check::Idle;
        original
            .call(START, Arguments::Empty {}, now, &mut event)
            .unwrap();
        let value = event.take().unwrap();
        let token = value["params"]["meta"]["challenge"].as_str().unwrap();
        let receipt = || Arguments::Receipt {
            challenge: token.to_owned(),
        };
        let mut other = Check::Idle;
        assert!(other.call(RECEIPT, receipt(), now, &mut event).is_none());
        other
            .call(START, Arguments::Empty {}, now, &mut event)
            .unwrap();
        assert_ne!(event.take().unwrap()["params"]["meta"]["challenge"], token);
        assert!(other.call(RECEIPT, receipt(), now, &mut event).is_none());
        let report = original
            .call(
                RECEIPT,
                receipt(),
                now + WINDOW.checked_sub(Duration::from_millis(1)).unwrap(),
                &mut event,
            )
            .unwrap();
        assert_eq!(report["state"], "receipt_observed");
        assert!(event.is_none());
    }
}
