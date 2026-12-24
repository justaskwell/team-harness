//! Only failed connections use a short retry. A response from the service
//! or a verified Retry-After retains its own independent deadline.
use crate::Error;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Backoff {
    transport: Option<Instant>,
    disconnected: bool,
    service: Option<Instant>,
    failures: u32,
}

impl Backoff {
    pub fn until(&self) -> Option<Instant> {
        self.transport.max(self.service)
    }

    pub fn pending(&self) -> bool {
        self.disconnected || self.failures > 0 || self.until().is_some()
    }

    pub fn hold(&mut self, now: Instant, wait: Duration) {
        // Bound Instant arithmetic. The durable deadline is checked again
        // before every request even when a very long delay is chunked.
        let limit = now + wait.min(Duration::from_hours(365 * 24));
        self.service = self.service.max(Some(limit));
    }

    pub fn failed(&mut self, error: &Error, now: Instant, jitter: u64) {
        let requested = error.data["retry_after"].as_u64().unwrap_or_default();
        if error.data["deferred"] == true {
            self.hold(now, Duration::from_secs(requested));
        } else if error.data["connection_failed"] == true && requested == 0 {
            // A failed tunnel need not change the OS network interfaces.
            // Discover recovery using the next real check, without a probe.
            let base = if self.disconnected { 4 } else { 2 };
            let wait = Duration::from_secs(base) + Duration::from_millis(jitter % 1001);
            self.transport = self.transport.max(Some(now + wait));
            self.disconnected = true;
        } else {
            self.failures = self.failures.saturating_add(1);
            let base = (2u64 << (self.failures - 1).min(6)).min(120);
            let delay = (base + jitter % (base / 2 + 1)).min(120);
            self.hold(now, Duration::from_secs(delay.max(requested)));
        }
    }

    pub fn connected(&mut self) {
        self.transport = None;
        self.disconnected = false;
    }

    pub fn read_succeeded(&mut self) {
        self.connected();
        // A concurrent request may still have received a service deadline.
        self.failures = 0;
    }

    pub fn ready(&mut self, now: Instant) -> bool {
        if self.until().is_some_and(|until| now < until) {
            return false;
        }
        self.transport = None;
        self.service = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn offline() -> Error {
        Error::new(1, "MAILBOX_UNAVAILABLE", "").data(json!({"connection_failed":true}))
    }

    #[test]
    fn long_outages_stay_bounded_then_reset() {
        let mut b = Backoff::default();
        let mut now = Instant::now();
        for i in 0..50 {
            b.failed(&offline(), now, 1000);
            let next = now + Duration::from_secs(if i == 0 { 3 } else { 5 });
            assert_eq!(b.until(), Some(next));
            assert!(!b.ready(next.checked_sub(Duration::from_millis(1)).unwrap()));
            assert!(b.ready(next));
            now = next;
        }
        b.read_succeeded();
        assert!(!b.pending());
        b.failed(&offline(), now, 0);
        assert_eq!(b.until(), Some(now + Duration::from_secs(2)));
        b.connected();
        assert!(b.ready(now));
    }

    #[test]
    fn no_network_hint_or_late_success_can_shorten_a_service_hold() {
        let now = Instant::now();
        let mut b = Backoff::default();
        let throttle = Error::new(1, "MAILBOX_THROTTLED", "").data(json!({"retry_after":180}));
        b.failed(&throttle, now, 0);
        b.failed(&offline(), now, 1000);
        b.connected();
        b.read_succeeded();
        b.hold(now, Duration::from_secs(12));
        let until = now + Duration::from_secs(180);
        assert_eq!(b.until(), Some(until));
        assert!(!b.ready(until.checked_sub(Duration::from_millis(1)).unwrap()));
        assert!(b.ready(until));
    }

    #[test]
    fn only_service_failures_increase_the_long_backoff() {
        let mut b = Backoff::default();
        let mut now = Instant::now();
        for _ in 0..8 {
            b.failed(&offline(), now, 0);
            now = b.until().unwrap();
            assert!(b.ready(now));
        }
        for delay in [2, 4, 8, 16, 32, 64, 120, 120] {
            b.failed(&Error::new(1, "MAILBOX_UNAVAILABLE", ""), now, 0);
            b.connected();
            assert_eq!(b.until(), Some(now + Duration::from_secs(delay)));
            now = b.until().unwrap();
            assert!(b.ready(now));
        }
        b.read_succeeded();
        b.failed(&Error::new(1, "MAILBOX_THROTTLED", ""), now, 0);
        assert!(!b.ready(now + Duration::from_secs(1)));
        assert!(b.ready(now + Duration::from_secs(2)));
    }
}
