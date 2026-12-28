use super::{
    delivery::Workers,
    polling::Poller,
    store::{self, Record, Registry, records},
};
use crate::Result;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

pub struct Listener {
    signal: SyncSender<()>,
    state: Arc<Mutex<Value>>,
    admission: Arc<Mutex<()>>,
    handle: thread::JoinHandle<()>,
}
impl Listener {
    pub fn new(stop: Arc<AtomicBool>) -> Result<Self> {
        let (signal, wake) = mpsc::sync_channel(1);
        let state = Arc::new(Mutex::new(
            json!({"listener_ready":false,"routes":[],"active_workers":0}),
        ));
        let report = state.clone();
        let admission = Arc::new(Mutex::new(()));
        let gate = admission.clone();
        let handle = thread::Builder::new()
            .name("th-messages".into())
            .spawn(move || listen(&stop, &wake, &report, &gate))?;
        Ok(Self {
            signal,
            state,
            admission,
            handle,
        })
    }
    // Never race a planned exec with a new worker claim. A busy service
    // keeps listening and checks the currently installed client again later.
    pub fn stop_if_idle(&self, stop: &AtomicBool) -> bool {
        let Ok(_admission) = self.admission.try_lock() else {
            return false;
        };
        if self.status()["active_workers"] != 0 {
            return false;
        }
        stop.store(true, Ordering::Release);
        self.notify();
        true
    }
    pub fn notify(&self) {
        let _ = self.signal.try_send(());
    }
    pub fn active(&self) -> usize {
        if self.handle.is_finished() {
            0
        } else {
            usize::try_from(self.status()["active_workers"].as_u64().unwrap_or(0))
                .unwrap_or(0)
                .max(1)
        }
    }
    pub fn status(&self) -> Value {
        if self.handle.is_finished() {
            return json!({"listener_ready":false,"blockers":["LISTENER_STOPPED"],"routes":[]});
        }
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[derive(Default)]
struct Inbox {
    rows: Vec<Record>,
    issues: Vec<String>,
    version: Option<(u64, std::time::SystemTime)>,
    check: Option<Instant>,
}
impl Inbox {
    fn scan(&mut self, force: bool) -> Result<&mut Vec<Record>> {
        let version = store::version()?;
        if force || self.version != version || self.check.is_none_or(|t| Instant::now() >= t) {
            let list = records()?;
            self.issues.clear();
            self.rows.clear();
            for item in list {
                match item {
                    Ok(r) => {
                        // Recheck unsettled handoffs even after cancellation.
                        let outstanding = [&r.question, &r.response]
                            .into_iter()
                            .flatten()
                            .any(|a| a.owner.is_some() || a.uncertain_shutdown());
                        if outstanding
                            || r.route.is_some() && !r.expired()
                            || r.work_direction()
                                .is_some_and(|side| r.attempt(side).is_none_or(|a| !a.stopped()))
                        {
                            self.rows.push(r);
                        }
                    }
                    Err(e) => self.issues.push(e.code),
                }
            }
            self.version = version;
            self.check = Some(Instant::now() + Duration::from_secs(60));
        }
        Ok(&mut self.rows)
    }
}

fn listen(
    stop: &Arc<AtomicBool>,
    wake: &Receiver<()>,
    report: &Mutex<Value>,
    admission: &Mutex<()>,
) {
    // Only this daemon owns the service lease. Finish the local change
    // before opening routes, spawning a worker or acknowledging readiness.
    let startup = admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let result = store::prepare();
    drop(startup);
    if let Err(error) = result {
        *report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = json!({"listener_ready":false,"active_workers":0,"routes":[],
                "blockers":["AGENT_UPGRADE_BLOCKED",error.code]});
        while !stop.load(Ordering::Acquire) {
            let _ = wake.recv_timeout(Duration::from_millis(250));
        }
        return;
    }
    let mut workers = Workers::default();
    let mut network = Poller::default();
    let mut next_scan = Instant::now();
    let mut turn = 0;
    let mut dirty = true;
    let mut prior = 0;
    let mut problems = Vec::new();
    let mut inbox = Inbox::default();
    loop {
        let permit = admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let closing = stop.load(Ordering::Acquire);
        let count = workers.reap(closing);
        if closing {
            // A blocked read cannot commit after stop. Dropping its handle
            // lets process exit close the socket. A write still needs draining.
            if count == 0 && !network.writing() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        let mut ready = true;
        let scan = dirty || prior != count || Instant::now() >= next_scan || network.due();
        if scan {
            problems.clear();
            let changed = network.collect();
            match (
                Registry::load(),
                inbox.scan(dirty || prior != count || changed),
            ) {
                (Ok(reg), Ok(rows)) => {
                    for r in &mut *rows {
                        if let Some(side) = r.shutdown()
                            && let Some(a) = r.attempt(side)
                            && a.process_group.is_some()
                            && !a.in_use()
                            && let Ok(fresh) = super::reconcile_shutdown(r, side, false, false)
                        {
                            *r = fresh;
                        }
                    }
                    if !rows.is_empty() {
                        turn = (turn + 1) % rows.len();
                        rows.rotate_left(turn);
                    }
                    for r in &*rows {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        if r.work_direction().is_some()
                            && let Err(e) = workers.admit(r, rows, &network)
                        {
                            problems.push(e.code);
                        }
                    }
                    if !stop.load(Ordering::Acquire) {
                        network.step(&reg, rows, stop);
                    }
                }
                (Err(e), _) | (_, Err(e)) => {
                    ready = false;
                    problems.push(e.code);
                }
            }
            problems.extend(inbox.issues.iter().cloned());
            next_scan = Instant::now() + Duration::from_secs(2);
        }
        prior = workers.count();
        let mut state = report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !scan {
            ready = state["listener_ready"] == true;
        }
        *state = json!({"listener_ready":ready,"active_workers":prior+network.active(),"routes":network.status(),"blockers":problems});
        drop((state, permit));
        dirty = wake.recv_timeout(Duration::from_millis(125)).is_ok();
    }
}
