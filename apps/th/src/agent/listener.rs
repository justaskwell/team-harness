use super::{
    delivery::Workers,
    polling::Poller,
    store::{Registry, records},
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
    handle: thread::JoinHandle<()>,
}
impl Listener {
    pub fn new(stop: Arc<AtomicBool>) -> Result<Self> {
        let (signal, wake) = mpsc::sync_channel(1);
        let state = Arc::new(Mutex::new(
            json!({"listener_ready":false,"routes":[],"active_workers":0}),
        ));
        let report = state.clone();
        let handle = thread::Builder::new()
            .name("th-messages".into())
            .spawn(move || listen(&stop, &wake, &report))?;
        Ok(Self {
            signal,
            state,
            handle,
        })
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

fn listen(stop: &Arc<AtomicBool>, wake: &Receiver<()>, report: &Mutex<Value>) {
    let mut workers = Workers::default();
    let mut network = Poller::default();
    let mut next_scan = Instant::now();
    let mut turn = 0;
    let mut dirty = true;
    let mut prior = 0;
    let mut problems = Vec::new();
    loop {
        let closing = stop.load(Ordering::Acquire);
        let count = workers.reap(closing);
        if closing {
            if count == 0 && network.active() == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        let mut ready = true;
        let scan = dirty || prior != count || Instant::now() >= next_scan || network.due();
        if scan {
            problems.clear();
            match (Registry::load(), records()) {
                (Ok(reg), Ok(list)) => {
                    let mut rows = Vec::new();
                    for item in list {
                        match item {
                            Ok(r) => rows.push(r),
                            Err(e) => problems.push(e.code),
                        }
                    }
                    if !rows.is_empty() {
                        turn = (turn + 1) % rows.len();
                        rows.rotate_left(turn);
                    }
                    for r in &rows {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        if r.direction().is_some()
                            && let Err(e) = workers.admit(r, &rows, &network)
                        {
                            problems.push(e.code);
                        }
                    }
                    if !stop.load(Ordering::Acquire) {
                        network.step(&reg, &rows, stop);
                    }
                }
                (Err(e), _) | (_, Err(e)) => {
                    ready = false;
                    problems.push(e.code);
                }
            }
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
        drop(state);
        dirty = wake.recv_timeout(Duration::from_millis(125)).is_ok();
    }
}
