//! Run two isolated CLI homes against the real handler and a CAS fixture.
//! The per-user service managers and Codex hosts are process doubles.
use super::*;
use std::{collections::BTreeSet, sync::Mutex};

#[derive(Default)]
pub(super) struct Mailbox {
    rows: crate::tests::mailbox::Memory,
    throttled: AtomicBool,
    lost_send: AtomicBool,
    lost_reply: AtomicBool,
    active: Mutex<BTreeSet<(String, String)>>,
    unregistered_read: AtomicBool,
}

impl Mailbox {
    pub(super) fn serve(&self, request: Request) -> Option<Response> {
        let body: Value = serde_json::from_slice(request.body()).unwrap();
        let command = &body["command"];
        let action = &command["action"];
        if action == "read" {
            if !self
                .active
                .lock()
                .unwrap()
                .iter()
                .any(|(id, _)| command["device_id"] == *id)
            {
                self.unregistered_read.store(true, Ordering::Release);
            }
            if !self.throttled.swap(true, Ordering::AcqRel) {
                return Some(Response::new(429).with_header("retry-after", "4"));
            }
        }
        let response =
            block_on(crate::mailbox::handle(request, &setting, &self.rows)).unwrap_or_else(error);
        if response.status() == 200 && (action == "register" || action == "unregister") {
            let profile = &command["profile"];
            let pair = (
                profile["device_id"].as_str().unwrap().to_owned(),
                profile["peer_id"].as_str().unwrap().to_owned(),
            );
            let mut active = self.active.lock().unwrap();
            if action == "register" {
                active.insert(pair);
            } else {
                active.remove(&pair);
            }
        }
        // Close after durable acceptance on each leg. Repeating a send or
        // reading the outstanding key must recover the exact original record.
        let lose = (action == "send"
            && command["exchange"]["kind"] == "ask"
            && !self.lost_send.swap(true, Ordering::AcqRel))
            || (action == "update"
                && command["change"]["action"] == "reply"
                && !self.lost_reply.swap(true, Ordering::AcqRel));
        if lose {
            assert_eq!(response.status(), 200);
            return None;
        }
        Some(response)
    }
}

#[test]
#[ignore = "requires the debug th binary and loopback access"]
fn cli_to_service_team_agents() {
    let (origin, state, worker) = start_server();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../th/tests/team_agent.py");
    let cli = Profile::new("alex", &origin).cli;
    let status = Command::new("python3")
        .arg("-B")
        .arg(script)
        .arg(cli)
        .arg(&origin)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .status()
        .unwrap();
    let commits = stop_server(&origin, &state, worker);
    assert_eq!(commits, 0);
    assert!(status.success());
    assert!(state.mailbox.throttled.load(Ordering::Acquire));
    assert!(state.mailbox.lost_send.load(Ordering::Acquire));
    assert!(state.mailbox.lost_reply.load(Ordering::Acquire));
    assert!(!state.mailbox.unregistered_read.load(Ordering::Acquire));
    assert!(state.mailbox.active.lock().unwrap().is_empty());
}
