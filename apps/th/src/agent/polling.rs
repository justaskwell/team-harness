//! A mailbox route multiplexes all of a user's registered conversations.
//! Read and write work have independent slots, deadlines and failures.
mod retry;
use super::{
    directory, invite, mailbox,
    store::{Attempt, Grant, Record, Registry, Route, lock, now, stale},
};
use crate::{Error, Result};
use mailbox::{READ_SCAN, TTL_SECS};
use retry::Backoff;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use th_mailbox::Exchange;
use uuid::Uuid;

fn withdrawn_here(entry: &Exchange, prior: Option<&Record>, route: &Route) -> bool {
    entry.cancelled
        && prior.is_some_and(|r| {
            r.withdrawn && r.sender.is_some() && entry.sender.device_id == route.device
        })
}

pub(super) fn import(route: &Route, entry: Exchange) -> Result<bool> {
    let _guard = lock("registry")?;
    // The registry lock serializes local IDs with new sends and invitations.
    // The original request ID is still used for every mailbox operation.
    let alias = Record::alias(route, &entry)?;
    let at_alias = Record::load(&alias)?;
    let same = |r: &Record| r.route.as_ref() == Some(route) && r.exchange.key() == entry.key();
    let aliased = at_alias.as_ref().is_some_and(same)
        || invite::reserved(&entry.request_id)?
        || Record::compacted(&entry.request_id)?
        || Record::load(&entry.request_id)?
            .as_ref()
            .is_some_and(|r| !same(r));
    let id = if aliased { &alias } else { &entry.request_id };
    if aliased && invite::reserved(id)? {
        return Err(stale());
    }
    let _request = lock(id)?;
    if Record::compacted(id)? {
        return Ok(false);
    }
    let reg = Registry::load()?;
    if reg.device != route.device || entry.expires_at <= now() {
        return Ok(false);
    }
    route.resolve()?;
    let sender = reg.team_peer(route, &entry.sender);
    let recipient = reg.team_peer(route, &entry.recipient);
    let prior = Record::load(id)?;
    let own_withdrawal = withdrawn_here(&entry, prior.as_ref(), route);
    let retiring = entry.retired && prior.is_some();
    if !own_withdrawal
        && !retiring
        && ((entry.recipient.device_id == route.device && recipient.is_none())
            || (entry.sender.device_id == route.device && sender.is_none())
            || sender.is_none() && recipient.is_none())
    {
        return Ok(false);
    }
    let mut fresh = false;
    let mut r = if let Some(mut r) = prior {
        if r.route.as_ref() != Some(route) || !entry.same_request(&r.exchange) {
            return Err(stale());
        }
        if entry.version < r.exchange.version || r.exchange == entry {
            return Ok(false);
        }
        if entry.retired {
            r.exchange.retired = true;
        }
        if r.exchange.retired && !entry.retired {
            return Ok(false);
        }
        if entry.version == r.exchange.version && r.exchange != entry {
            return Err(stale());
        }
        if let Some(answer) = &entry.reply {
            if r.answer.as_ref().is_some_and(|a| a != answer) {
                return Err(stale());
            }
            fresh = r.answer.is_none();
            r.answer = Some(answer.clone());
        }
        r
    } else {
        let Some(peer) = recipient else {
            // A missing outbound receipt cannot be reconstructed as a new request.
            return Ok(false);
        };
        if entry.retired {
            return Ok(false);
        }
        fresh = true;
        Record {
            format: super::store::FORMAT,
            local_id: aliased.then_some(alias),
            issued: entry.expires_at.saturating_sub(TTL_SECS),
            sender: sender.map(|p| p.binding.clone()),
            recipient: Some(peer.binding.clone()),
            route: Some(route.clone()),
            target: entry.recipient.peer_id.clone(),
            answer: entry.reply.clone(),
            withdrawn: false,
            question: None,
            response: None,
            prior_attempts: Vec::new(),
            invitation: None,
            autopilot: None,
            committed_receipt: None,
            transfer_error: None,
            sending: false,
            exchange: entry.clone(),
        }
    };
    r.sending = false;
    // A delayed receipt proves storage, not that a revoked membership
    // or an expired exchange is eligible for another handoff.
    if !r.transfer_error.as_deref().is_some_and(denied) || entry.cancelled || entry.retired {
        r.transfer_error = None;
    }
    r.withdrawn |= entry.cancelled;
    r.exchange = entry;
    r.save()?;
    Ok(fresh && !r.inactive())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Withdraw,
    Send,
    Answer,
    Ack(bool),
}
pub(super) fn withdrawal_pending(r: &Record) -> bool {
    pending(r) == Some(Action::Withdraw)
}
fn pending(r: &Record) -> Option<Action> {
    if r.expired() || r.route.is_none() || r.transfer_error.as_deref().is_some_and(terminal) {
        return None;
    }
    let e = &r.exchange;
    if r.withdrawn || e.cancelled {
        return (r.sender.is_some() && !e.cancelled && (e.version > 0 || r.sending))
            .then_some(Action::Withdraw);
    }
    if e.retired {
        return None;
    }
    if e.version == 0 && r.sender.is_some() {
        return Some(Action::Send);
    }
    if r.recipient.is_some() {
        if !e.received {
            return Some(Action::Ack(false));
        }
        if r.answer.is_some() && e.reply.is_none() {
            return Some(Action::Answer);
        }
    }
    if r.sender.is_some() && e.reply.is_some() && !e.reply_received {
        return Some(Action::Ack(true));
    }
    None
}
// Membership and destination checks can run for several seconds. Reopen
// both records after those reads. Drop both locks before the HTTP write.
fn admit_body(snapshot: &Record, action: Action) -> Result<bool> {
    let _reg = lock("registry")?;
    let _guard = lock(snapshot.id())?;
    let mut fresh = Record::get(snapshot.id())?;
    if fresh.route != snapshot.route
        || fresh.sender != snapshot.sender
        || fresh.recipient != snapshot.recipient
        || fresh.exchange != snapshot.exchange
        || fresh.answer != snapshot.answer
        || pending(&fresh) != Some(action)
        || !Registry::load()?.authorized(&fresh)
    {
        return Ok(false);
    }
    // Once admitted, cancellation must reconcile even a lost send receipt.
    if action == Action::Send && !fresh.sending {
        fresh.sending = true;
        fresh.save()?;
    }
    Ok(true)
}

fn transfer(route: &Route, id: &str) -> Result<Event> {
    let r = {
        let _reg = lock("registry")?;
        let _guard = lock(id)?;
        let r = Record::get(id)?;
        if r.route.as_ref() != Some(route) {
            return Err(stale());
        }
        if pending(&r) != Some(Action::Withdraw) && !Registry::load()?.authorized(&r) {
            // A local cancellation or retirement can win the admission race.
            return Ok(Event::Quiet);
        }
        r
    };
    let c = route.resolve()?;
    let e = &r.exchange;
    let Some(action) = pending(&r) else {
        return Ok(Event::Quiet);
    };
    let admit = || admit_body(&r, action);
    let result = match action {
        Action::Withdraw => mailbox::cancel(&c, e).map(Some),
        Action::Answer => mailbox::reply(&c, e, r.answer.as_ref().ok_or_else(stale)?, admit),
        Action::Send => mailbox::send(&c, e, admit),
        Action::Ack(reply) => mailbox::ack(&c, e, reply).map(Some),
    };
    match result {
        Ok(None) => Ok(Event::Quiet),
        Ok(Some(next)) => {
            let answered = action == Action::Answer
                && next.reply.is_some()
                && !next.cancelled
                && !next.retired;
            let changed = import(route, next)?;
            if changed || answered {
                Ok(Event::Active)
            } else if action == Action::Send && e.kind == "ask" {
                Ok(Event::Waiting)
            } else {
                Ok(Event::Sent)
            }
        }
        Err(err) => {
            let _guard = lock(id)?;
            let mut fresh = Record::get(id)?;
            if fresh.withdrawn == r.withdrawn
                && (fresh.exchange.version == e.version || denied(&err.code))
            {
                fresh.transfer_error = Some(err.code.clone());
                fresh.save()?;
            }
            if terminal(&err.code) {
                Ok(Event::Quiet)
            } else {
                Err(err)
            }
        }
    }
}
fn denied(code: &str) -> bool {
    matches!(code, "MAILBOX_RETIRED" | "MAILBOX_EXPIRED")
}
fn terminal(code: &str) -> bool {
    denied(code) || matches!(code, "MAILBOX_CONFLICT" | "MAILBOX_INPUT")
}
enum Event {
    Sent,
    Active,
    Waiting,
    Quiet,
    Page {
        active: bool,
        cursor: Option<String>,
        imported: bool,
    },
}
type Work = JoinHandle<Result<Event>>;
fn read(
    route: &Route,
    known: &[Exchange],
    cursor: Option<&str>,
    stop: &AtomicBool,
) -> Result<Event> {
    let page = mailbox::read(&route.resolve()?, &route.device, known, cursor)?;
    let mut active = false;
    let imported = !page.items.is_empty();
    for change in page.items {
        if stop.load(Ordering::Acquire) {
            return Err(stale());
        }
        match import(route, change) {
            Ok(new) => active |= new,
            // A single conflicting or damaged receipt must not hold the cursor.
            // Leave its version unacknowledged so that a repair can reconcile it.
            Err(e) if matches!(e.code.as_str(), "AGENT_CHANGED" | "AGENT_RECORD_INVALID") => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Event::Page {
        active,
        cursor: page.next_cursor,
        imported,
    })
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Cadence {
    Idle,
    Active,
    Waiting,
    Cooling,
}
impl Cadence {
    const fn seconds(self) -> u64 {
        match self {
            Self::Active => 2,
            Self::Waiting | Self::Cooling => 5,
            Self::Idle => 10,
        }
    }
    const fn reason(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Cooling => "cooldown",
            Self::Idle => "idle",
        }
    }
    const fn complete(self, fresh: bool, waiting: bool) -> Self {
        if fresh {
            Self::Active
        } else if waiting {
            Self::Waiting
        } else if matches!(self, Self::Active | Self::Waiting) {
            Self::Cooling
        } else {
            Self::Idle
        }
    }
}
fn deadline(delay: u64) -> Instant {
    Instant::now() + Duration::from_secs(delay)
}
struct RouteState {
    cadence: Cadence,
    next: Instant,
    last: Option<u64>,
    cursor: Option<String>,
    fresh: bool,
    backoff: Backoff,
    blocker: Option<String>,
    suspended: bool,
    read: Option<Work>,
    write: Option<Work>,
    finished: Vec<Result<Event>>,
    registered: bool,
}
impl RouteState {
    fn new() -> Self {
        Self {
            cadence: Cadence::Idle,
            next: Instant::now(),
            last: None,
            cursor: None,
            fresh: false,
            backoff: Backoff::default(),
            blocker: None,
            suspended: false,
            read: None,
            write: None,
            finished: Vec::new(),
            registered: false,
        }
    }
    fn failed(&mut self, e: &Error) {
        self.blocker = Some(e.code.clone());
        if e.exit == 3 {
            self.suspended = true;
            return;
        }
        if e.data["defer_failed"] == true {
            self.blocker = Some("AGENT_BACKOFF_WRITE_FAILED".into());
        }
        let noise = u64::from(Uuid::new_v4().as_fields().0);
        self.backoff.failed(e, Instant::now(), noise);
    }
    // Harvest before taking the inbox snapshot. Handles which finish after
    // this point keep their slots until the next scan.
    fn collect(&mut self) -> bool {
        let mut reload = false;
        for reading in [true, false] {
            let slot = if reading {
                &mut self.read
            } else {
                &mut self.write
            };
            if !slot.as_ref().is_some_and(JoinHandle::is_finished) {
                continue;
            }
            let outcome = slot.take().unwrap().join().unwrap_or_else(|_| Err(stale()));
            reload |= !matches!(
                outcome,
                Ok(Event::Page {
                    imported: false,
                    ..
                })
            );
            self.finished.push(outcome);
        }
        reload
    }
    fn finish(&mut self, waiting: bool) {
        for outcome in std::mem::take(&mut self.finished) {
            let event = match outcome {
                Ok(e) => e,
                Err(e) => {
                    self.failed(&e);
                    continue;
                }
            };
            match event {
                Event::Page { active, cursor, .. } => {
                    self.last = Some(now());
                    self.backoff.read_succeeded();
                    if !self.suspended && self.backoff.until().is_none() {
                        self.blocker = None;
                    }
                    self.cursor = cursor;
                    self.fresh |= active;
                    if self.cursor.is_some() {
                        self.next = Instant::now();
                    } else {
                        self.cadence = self.cadence.complete(self.fresh, waiting);
                        self.next = deadline(self.cadence.seconds());
                        self.fresh = false;
                    }
                }
                Event::Active | Event::Waiting | Event::Sent => {
                    if self.backoff.pending() {
                        self.backoff.connected();
                        self.next = Instant::now();
                    }
                    if matches!(event, Event::Sent) {
                        continue;
                    }
                    if matches!(event, Event::Active) {
                        // A read started before the reply cannot establish
                        // that activity has subsided since its confirmation.
                        self.fresh |= self.read.is_some() || self.cursor.is_some();
                        self.cadence = Cadence::Active;
                    } else if self.cadence != Cadence::Active {
                        self.cadence = Cadence::Waiting;
                    }
                    self.next = self.next.min(deadline(self.cadence.seconds()));
                }
                Event::Quiet => (),
            }
        }
        // Withdrawal and expiry can end a wait between checks. Keep the
        // earlier deadline as the one cooldown check, even without a read.
        if self.cadence == Cadence::Waiting && !waiting {
            self.cadence = Cadence::Cooling;
        }
    }
    fn resume(&mut self, r: &Route) -> bool {
        if let Err(e) = r.access() {
            self.suspended = true;
            self.blocker = Some(e.code);
            return false;
        }
        if self.suspended {
            self.suspended = false;
            self.blocker = None;
            self.backoff.connected();
            self.next = Instant::now();
        }
        if !self.backoff.ready(Instant::now()) {
            return false;
        }
        // A different process (including a delivery worker) can extend this
        // deadline between scans. Reconcile it before granting either slot.
        match r.retry_after() {
            Ok(Duration::ZERO) => return true,
            Ok(wait) => {
                self.backoff.hold(Instant::now(), wait);
                self.blocker = Some("MAILBOX_RETRY_AFTER".into());
            }
            Err(_) => {
                self.backoff.hold(Instant::now(), Duration::from_secs(120));
                self.blocker = Some("AGENT_RECORD_INVALID".into());
            }
        }
        false
    }
    fn report(&self, r: &Route) -> Value {
        let retry_at = self.backoff.until();
        let delay = retry_at
            .unwrap_or(self.next)
            .saturating_duration_since(Instant::now())
            .as_secs();
        let reason = if self.suspended {
            "access_required"
        } else if self.backoff.pending() || self.blocker.is_some() {
            // Expiry allows the next request. Only its result can prove recovery.
            "backoff"
        } else if !self.registered {
            "retiring"
        } else if self.cursor.is_some() {
            "continuation"
        } else {
            self.cadence.reason()
        };
        json!({"connection_id":r.connection,"last_contact":self.last,"reason":reason,"interval_seconds":self.cadence.seconds(),
            "next_check":(self.registered&&!self.suspended).then_some(now()+delay),"retry_at":retry_at.map(|_|now()+delay),
            "in_flight":self.read.is_some(),"blocker":self.blocker,"next_action":self.suspended.then_some("Verify the connection and sign in again.")})
    }
}

#[derive(Default)]
pub(super) struct Poller {
    routes: BTreeMap<Route, RouteState>,
    previous: Option<u64>,
}
impl Poller {
    pub fn reconnected(&self, r: &Record, a: &Attempt) -> bool {
        let Some(route) = r.route.as_ref().and_then(|route| self.routes.get(route)) else {
            return false;
        };
        !a.submitted
            && route.blocker.is_none()
            && route.last.is_some_and(|contact| contact > a.updated)
            && matches!(
                a.error.as_deref(),
                Some(
                    "MAILBOX_UNAVAILABLE"
                        | "MAILBOX_CHANGED"
                        | "MAILBOX_ACCESS_DENIED"
                        | "MAILBOX_THROTTLED"
                        | "LOGIN_REQUIRED"
                        | "IDENTITY_UNAVAILABLE"
                        | "IDENTITY_RATE_LIMITED"
                        | "DIRECTORY_TIMEOUT"
                        | "ACCESS_DENIED"
                        | "TEAM_REQUIRED"
                )
            )
    }
    pub fn writing(&self) -> bool {
        self.routes
            .values()
            .any(|s| s.write.as_ref().is_some_and(|h| !h.is_finished()))
    }
    pub fn active(&self) -> usize {
        self.routes
            .values()
            .map(|s| {
                usize::from(
                    s.read.is_some() && !s.read.as_ref().is_some_and(JoinHandle::is_finished),
                ) + usize::from(
                    s.write.is_some() && !s.write.as_ref().is_some_and(JoinHandle::is_finished),
                )
            })
            .sum()
    }
    pub fn collect(&mut self) -> bool {
        let mut reload = false;
        for state in self.routes.values_mut() {
            reload |= state.collect();
        }
        reload
    }
    pub fn due(&self) -> bool {
        self.routes.values().any(|s| {
            s.read.as_ref().is_some_and(JoinHandle::is_finished)
                || s.write.as_ref().is_some_and(JoinHandle::is_finished)
                || (s.registered
                    && !s.suspended
                    && s.read.is_none()
                    && s.backoff.until().unwrap_or(s.next) <= Instant::now())
        })
    }
    pub fn status(&self) -> Value {
        Value::Array(self.routes.iter().map(|(r, s)| s.report(r)).collect())
    }
    fn reconcile_routes(&mut self, reg: &Registry, rows: &[Record]) {
        for state in self.routes.values_mut() {
            state.registered = false;
        }
        for grant in reg
            .peers
            .iter()
            .flat_map(|p| &p.teams)
            .filter(|g| g.published)
        {
            self.routes
                .entry(grant.route.clone())
                .or_insert_with(RouteState::new)
                .registered = true;
        }
        for grant in &reg.removals {
            self.routes
                .entry(grant.route.clone())
                .or_insert_with(RouteState::new);
        }
        for r in rows.iter().filter(|r| pending(r) == Some(Action::Withdraw)) {
            if let Some(route) = &r.route {
                self.routes
                    .entry(route.clone())
                    .or_insert_with(RouteState::new);
            }
        }
    }
    pub fn step(&mut self, reg: &Registry, rows: &[Record], stop: &Arc<AtomicBool>) {
        let wake = self
            .previous
            .replace(now())
            .is_some_and(|t| now().saturating_sub(t) > 4);
        self.reconcile_routes(reg, rows);
        let mut capacity = 8usize.saturating_sub(self.active());
        for (route, state) in &mut self.routes {
            let here = |r: &&Record| r.route.as_ref() == Some(route) && !r.expired();
            let waiting = rows.iter().filter(here).any(|r| {
                r.sender.is_some()
                    && r.exchange.kind == "ask"
                    && r.exchange.version > 0
                    && r.answer.is_none()
                    && reg.authorized(r)
            });
            if wake {
                state.backoff.connected();
                state.next = Instant::now();
            }
            state.finish(waiting);
            // Reconcile local access even when all network slots are busy.
            if stop.load(Ordering::Acquire) || !state.resume(route) || capacity == 0 {
                continue;
            }
            if state.write.is_none() {
                let removal = reg.removals.iter().find(|g| &g.route == route);
                state.write = Self::outgoing(route, removal, rows, reg);
                capacity -= usize::from(state.write.is_some());
            }
            if !state.registered
                || capacity == 0
                || state.read.is_some()
                || state.next > Instant::now()
            {
                continue;
            }
            let after = mailbox::after(state.cursor.as_deref());
            let mut known = rows
                .iter()
                .filter(here)
                .filter(|r| {
                    r.exchange.version > 0
                        && r.exchange.request_id.as_str() > after
                        && (r.recipient.is_some()
                            || !(r.exchange.retired
                                || r.exchange.cancelled
                                || r.exchange.reply_received
                                || r.exchange.kind == "tell" && r.exchange.received))
                })
                .map(|r| &r.exchange)
                .collect::<Vec<_>>();
            known.sort_by(|a, b| a.request_id.cmp(&b.request_id));
            known.dedup_by(|a, b| a.request_id == b.request_id);
            let known = known
                .into_iter()
                .take(READ_SCAN + 1)
                .cloned()
                .collect::<Vec<_>>();
            let r = route.clone();
            let pos = state.cursor.clone();
            let closing = stop.clone();
            state.read = Some(thread::spawn(move || {
                read(&r, &known, pos.as_deref(), &closing)
            }));
            capacity -= 1;
        }
        self.routes.retain(|r, s| {
            s.registered
                || s.write.is_some()
                || s.read.is_some()
                || reg.removals.iter().any(|g| g.route == *r)
                || rows.iter().any(|row| {
                    row.route.as_ref() == Some(r) && pending(row) == Some(Action::Withdraw)
                })
        });
    }
    fn outgoing(
        route: &Route,
        removal: Option<&Grant>,
        rows: &[Record],
        reg: &Registry,
    ) -> Option<Work> {
        let candidate = rows
            .iter()
            .filter(|r| r.route.as_ref() == Some(route))
            .filter_map(|r| {
                let action = pending(r)?;
                if action != Action::Withdraw && !reg.authorized(r) {
                    return None;
                }
                Some((u8::from(action != Action::Withdraw), r))
            })
            .min_by_key(|row| row.0);
        if let Some(g) = removal
            && !matches!(candidate, Some((0, _)))
        {
            let g = g.clone();
            return Some(thread::spawn(move || {
                directory::remove_grant(&g).map(|()| Event::Quiet)
            }));
        }
        let id = candidate?.1.id().to_owned();
        let route = route.clone();
        Some(thread::spawn(move || transfer(&route, &id)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collection_invalidates_the_inbox_only_when_work_can_have_changed_it() {
        let mut state = RouteState::new();
        for imported in [false, true] {
            state.read = Some(thread::spawn(move || {
                Ok(Event::Page {
                    active: false,
                    cursor: None,
                    imported,
                })
            }));
            let deadline = Instant::now() + Duration::from_secs(2);
            while !state.read.as_ref().unwrap().is_finished() {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            assert_eq!(state.collect(), imported);
            assert!(state.read.is_none());
            state.finish(false);
            assert!(state.finished.is_empty());
        }
        // A write completing after collection cannot be joined and repeated
        // with the same stale rows. Only the next scan can reuse this slot.
        state.write = Some(thread::spawn(|| Ok(Event::Quiet)));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !state.write.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        state.finish(false);
        assert!(state.write.is_some());
        assert!(state.collect());
        assert!(!state.collect());
    }
    #[test]
    fn successful_transfer_brings_forward_only_a_failed_connection() {
        for receipt in [Event::Active, Event::Waiting, Event::Sent] {
            let mut state = RouteState::new();
            state.next = deadline(10);
            state.failed(
                &Error::new(1, "MAILBOX_UNAVAILABLE", "").data(json!({"connection_failed":true})),
            );
            assert!(state.backoff.until().is_some());
            state.finished.push(Ok(receipt));
            state.finish(false);
            assert!(state.backoff.ready(Instant::now()));
            assert!(state.next <= Instant::now());
        }
        let mut state = RouteState::new();
        state.failed(&Error::new(1, "MAILBOX_THROTTLED", "").data(json!({"retry_after":30})));
        let original = state.backoff.until().unwrap();
        state.finished.push(Ok(Event::Waiting));
        state.finish(true);
        assert_eq!(state.backoff.until(), Some(original));
        assert!(!state.backoff.ready(Instant::now()));
    }

    #[test]
    fn restart_keeps_the_blocker_until_the_first_successful_response() {
        let mut state = RouteState::new();
        let route = Route {
            connection: "session".into(),
            workspace: "workspace".into(),
            server: "https://example.invalid/".into(),
            account: "user".into(),
            device: "device".into(),
            application: "app".into(),
            space: "qa".into(),
        };
        state.registered = true;
        state.blocker = Some("MAILBOX_RETRY_AFTER".into());
        state.backoff.hold(Instant::now(), Duration::ZERO);
        assert!(state.backoff.ready(Instant::now()));
        assert_eq!(state.report(&route)["reason"], "backoff");
        state.finished.push(Ok(Event::Page {
            active: false,
            cursor: None,
            imported: false,
        }));
        state.finish(false);
        assert_eq!(state.report(&route)["reason"], "idle");
        assert!(state.report(&route)["blocker"].is_null());
    }

    #[test]
    fn confirmation_between_pages_survives_the_empty_tail_only_once() {
        let mut state = RouteState::new();
        let quiet = |cursor| {
            Ok(Event::Page {
                active: false,
                cursor,
                imported: false,
            })
        };
        state.finished.push(quiet(Some("tail".into())));
        state.finished.push(Ok(Event::Active));
        state.finish(true);
        state.finished.push(quiet(None));
        state.finish(true);
        assert_eq!(state.cadence, Cadence::Active);
        state.finished.push(quiet(None));
        state.finish(true);
        assert_eq!(state.cadence, Cadence::Waiting);
    }

    #[test]
    fn intervals_follow_activity_across_pages_and_quiet_checks() {
        let mut s = Cadence::Idle;
        assert_eq!(s.complete(false, false).seconds(), 10);
        s = s.complete(true, true);
        assert_eq!(s.seconds(), 2);
        s = s.complete(false, true);
        assert_eq!(s.seconds(), 5);
        s = s.complete(false, false);
        assert_eq!(s, Cadence::Cooling);
        assert_eq!(s.complete(false, false), Cadence::Idle);
        assert_eq!(Cadence::Active.complete(false, false), Cadence::Cooling);
    }
}
