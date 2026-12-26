//! The user service reads only the registration index and private state. All
//! checkout I/O, code review and execution happen in isolated worker processes.
use super::{Settings, Store, calendar::Calendar, runs, store};
use crate::{Result, workspace};
use chrono::{DateTime, Local, SecondsFormat};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const RESCAN: Duration = Duration::from_secs(15);
const MAX_WORKERS: usize = 8;
type Key = (String, String);
type Time = DateTime<Local>;

fn key_store(key: &Key) -> Store<'_> {
    Store {
        id: &key.0,
        name: &key.1,
    }
}

fn stamp(time: Time) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, false)
}

// A fresh service starts with future slots only. Leave room for launchd's
// five-second throttle and the normal readiness check.
fn relaunch_window(now: Time, mut due: impl Iterator<Item = Time>) -> bool {
    let until = now + chrono::Duration::seconds(10);
    due.all(|next| next > until)
}

struct Clock {
    calendar: Calendar,
    next: Time,
}

impl Clock {
    fn load(settings: &Settings, since: Time) -> Result<Option<Self>> {
        let Some(grant) = &settings.grant else {
            return Ok(None);
        };
        let calendar = Calendar::parse(&grant.cron)?;
        // A new daemon starts in the future. During a running session a
        // lost notification must not lose a crossing since the last read.
        let activated = grant
            .activated
            .parse::<Time>()
            .map_err(|_| super::changed())?;
        let next = calendar.closest(&since.max(activated), true)?;
        Ok(Some(Self { calendar, next }))
    }

    fn take(&mut self, now: Time) -> Result<Time> {
        let due = self.calendar.closest(&now, false)?;
        self.next = self.calendar.closest(&now, true)?;
        Ok(due)
    }
}

struct Run {
    id: Value,
    live: bool,
    scheduled: bool,
}

struct Slot {
    revision: String,
    clock: Option<Clock>,
    run: Option<Run>,
}

impl Slot {
    fn load(settings: Settings, previous: Option<Self>, since: Time) -> Result<Self> {
        if let Some(slot) = previous
            && slot.revision == settings.revision
            && slot.clock.is_some() == settings.grant.is_some()
            && slot.clock.as_ref().is_none_or(|clock| {
                clock.next.with_timezone(&Local).offset() == clock.next.offset()
            })
        {
            return Ok(slot);
        }
        let clock = Clock::load(&settings, since)?;
        Ok(Self {
            revision: settings.revision,
            clock,
            run: None,
        })
    }

    fn reconcile(&mut self, key: &Key) -> Result<()> {
        let store = key_store(key);
        self.run = match store.runs()?.active {
            Some(active) => Some(Run {
                id: active["run_id"].clone(),
                live: store.running(&active)?,
                scheduled: active["trigger"] == "scheduled",
            }),
            None => None,
        };
        Ok(())
    }

    fn has_worker(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.live && r.scheduled)
    }

    fn unknown(&self) -> bool {
        self.run.as_ref().is_some_and(|r| !r.live)
    }
}

pub(crate) struct Dispatcher {
    slots: BTreeMap<Key, Slot>,
    children: BTreeMap<Key, Child>,
    blockers: Vec<Value>,
    ready: bool,
    refreshed: Instant,
    observed: Time,
    ticked: Time,
}

impl Dispatcher {
    pub(crate) fn new() -> Self {
        let now = Local::now();
        let mut service = Self {
            slots: BTreeMap::new(),
            children: BTreeMap::new(),
            blockers: Vec::new(),
            ready: false,
            refreshed: Instant::now(),
            observed: now,
            ticked: now,
        };
        service.refresh();
        service
    }

    pub(crate) fn refresh(&mut self) {
        self.refreshed = Instant::now();
        let since = std::mem::replace(&mut self.observed, Local::now());
        let mut previous = std::mem::take(&mut self.slots);
        self.blockers.clear();
        let rows = workspace::schedule_rows(&mut self.blockers);
        self.ready = rows.is_ok();
        let rows = match rows {
            Ok(rows) => rows,
            Err(e) => {
                self.blockers.push(json!({"code":e.code}));
                return;
            }
        };
        for row in rows {
            let id = row.local_id;
            let reports = match store::scan(&id) {
                Ok(list) => list,
                Err(e) => {
                    self.blockers.push(json!({"local_id":id,"code":e.code}));
                    continue;
                }
            };
            for settings in reports {
                let settings = match settings {
                    Ok(s) => s,
                    Err(e) => {
                        self.blockers.push(json!({"local_id":id,"code":e.code}));
                        continue;
                    }
                };
                let key = (id.clone(), settings.name.clone());
                match Slot::load(settings, previous.remove(&key), since) {
                    Ok(mut slot) => {
                        if let Err(e) = slot.reconcile(&key) {
                            self.blockers
                                .push(json!({"local_id":id,"task":key.1,"code":e.code}));
                            continue;
                        }
                        self.slots.insert(key, slot);
                    }
                    Err(e) => self
                        .blockers
                        .push(json!({"local_id":id,"task":key.1,"code":e.code})),
                }
            }
        }
    }

    fn worker_count(&self) -> usize {
        // A replacement service cannot reap a worker it did not spawn.
        // Its durable claim and live lease still count against admission.
        self.children.len()
            + self
                .slots
                .iter()
                .filter(|(key, slot)| slot.has_worker() && !self.children.contains_key(*key))
                .count()
    }

    pub(crate) fn status(&self) -> Value {
        let mut tasks = Vec::new();
        let mut blockers = self.blockers.clone();
        for (key, slot) in &self.slots {
            if slot.unknown() {
                blockers
                    .push(json!({"local_id":key.0,"task":key.1,"code":"SCHEDULE_OUTCOME_UNKNOWN"}));
            }
            let active = if self.children.contains_key(key) {
                key_store(key)
                    .runs()
                    .ok()
                    .and_then(|runs| runs.active)
                    .map(|run| run["run_id"].clone())
            } else {
                slot.run.as_ref().map(|run| run.id.clone())
            };
            tasks.push(
                json!({"local_id":key.0,"task":key.1,"loaded_revision":slot.revision,
                "enabled":slot.clock.is_some(),"active_run_id":active,
                "next_run_at":slot.clock.as_ref().map(|c|stamp(c.next))}),
            );
        }
        json!({"tasks":tasks,"active_workers":self.worker_count(),
            "scheduler_ready":self.ready,"blockers":blockers})
    }

    pub(crate) fn active(&mut self) -> usize {
        self.children.retain(|key, child| {
            if matches!(child.try_wait(), Ok(Some(_))) {
                if let Some(slot) = self.slots.get_mut(key) {
                    let _ = slot.reconcile(key);
                }
                return false;
            }
            true
        });
        for (key, slot) in &mut self.slots {
            if slot.run.as_ref().is_some_and(|r| r.live) && !self.children.contains_key(key) {
                // Keep the last confirmed live claim on inspection failure.
                let _ = slot.reconcile(key);
            }
        }
        self.worker_count()
    }

    pub(crate) fn has_relaunch_window(&self) -> bool {
        let due = self
            .slots
            .values()
            .filter_map(|slot| Some(slot.clock.as_ref()?.next));
        relaunch_window(Local::now(), due)
    }

    pub(crate) fn tick(&mut self) {
        let mut active = self.active();
        let now = Local::now();
        let previous = std::mem::replace(&mut self.ticked, now);
        // A move to another time zone changes the offset of the *same*
        // instant. A normal DST transition must preserve a due wake-up.
        let changed =
            now < previous || previous.with_timezone(&Local).offset() != previous.offset();
        if changed {
            self.observed = now;
            self.slots.clear();
        }
        if changed
            || now.signed_duration_since(previous).num_seconds() > 2
            || self.refreshed.elapsed() >= RESCAN
        {
            self.refresh();
            active = self.worker_count();
        }
        let mut due: Vec<_> = self
            .slots
            .iter_mut()
            .filter_map(|(key, slot)| {
                let next = slot.clock.as_ref()?.next;
                (next <= now).then_some((next, key, slot))
            })
            .collect();
        // Preserve oldest-first ordering under saturation. A later dispatch
        // coalesces to the most recent due minute instead of draining a backlog.
        due.sort_unstable_by_key(|(time, ..)| *time);
        for (_, key, slot) in due {
            let busy = slot.has_worker() || self.children.contains_key(key);
            let unknown = slot.unknown();
            if !busy && !unknown && active >= MAX_WORKERS {
                continue;
            }
            let revision = &slot.revision;
            let Ok(occurrence) = slot.clock.as_mut().expect("due clock").take(now) else {
                continue;
            };
            let due = stamp(occurrence);
            let store = key_store(key);
            if unknown {
                runs::note(
                    &store,
                    revision,
                    &due,
                    "blocked",
                    &json!("SCHEDULE_OUTCOME_UNKNOWN"),
                );
                continue;
            }
            if busy {
                runs::note(&store, revision, &due, "skipped", &json!("SCHEDULE_BUSY"));
                continue;
            }
            let child = std::env::current_exe().and_then(|exe| {
                Command::new(exe)
                    .args(["__schedule-worker", store.id, store.name, revision, &due])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            });
            match child {
                Ok(child) => {
                    self.children.insert(key.clone(), child);
                    active += 1;
                }
                Err(_) => runs::note(
                    &store,
                    revision,
                    &due,
                    "failed",
                    &json!("SCHEDULE_WORKER_FAILED"),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::Grant;

    fn task(version: &str) -> Settings {
        Settings {
            name: "check".into(),
            revision: version.into(),
            grant: Some(Grant {
                activated: "2026-01-01T00:00:01Z".into(),
                cron: "* * * * *".into(),
                fingerprint: "test".into(),
                secrets: None,
            }),
            ..Settings::default()
        }
    }

    fn at(time: &str) -> Time {
        time.parse().unwrap()
    }

    #[test]
    fn relaunch_waits_for_every_imminent_or_overdue_slot() {
        let now = at("2026-01-01T01:00:50Z");
        let later = at("2026-01-01T01:02:00Z");
        let next = at("2026-01-01T01:01:00Z");
        assert!(relaunch_window(now, std::iter::empty()));
        assert!(relaunch_window(
            now - chrono::Duration::seconds(1),
            [next].into_iter()
        ));
        for t in [now, next, next + chrono::Duration::seconds(1)] {
            assert!(!relaunch_window(t, [later, next].into_iter()));
        }
        assert!(relaunch_window(next, [later].into_iter()));
    }

    #[test]
    fn fresh_start_skips_old_minutes_sleep_coalesces_and_resume_retains_next() {
        let since = at("2026-01-01T01:00:00Z");
        let mut slot = Slot::load(task("a"), None, since).unwrap();
        let clock = slot.clock.as_mut().unwrap();
        assert_eq!(clock.next, at("2026-01-01T01:01:00Z"));
        let wake = at("2026-01-01T04:11:37Z");
        let due = clock.take(wake).unwrap();
        assert_eq!(due, at("2026-01-01T04:11:00Z"));
        assert_eq!(clock.next, at("2026-01-01T04:12:00Z"));
        let later = at("2026-01-01T04:15:31Z");
        let slot = Slot::load(task("a"), Some(slot), later).unwrap();
        assert_eq!(
            slot.clock.as_ref().unwrap().next,
            at("2026-01-01T04:12:00Z")
        );
        let fresh = Slot::load(task("b"), Some(slot), later).unwrap();
        assert_eq!(
            fresh.clock.as_ref().unwrap().next,
            at("2026-01-01T04:16:00Z")
        );
        let disabled = Settings {
            revision: "c".into(),
            ..Settings::default()
        };
        assert!(
            Slot::load(disabled, Some(fresh), later)
                .unwrap()
                .clock
                .is_none()
        );
    }

    #[test]
    fn lost_notification_cannot_backdate_permission() {
        let before = at("2026-01-01T00:02:43Z");
        let mut added = task("new");
        added.grant.as_mut().unwrap().activated = "2026-01-01T00:03:12Z".into();
        let clock = Clock::load(&added, before).unwrap().unwrap();
        assert_eq!(clock.next, at("2026-01-01T00:04:00Z"));
    }
}
