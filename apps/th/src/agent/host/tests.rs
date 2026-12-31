use super::*;
use std::{cell::RefCell, fs};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    receipt: RefCell<Vec<Value>>,
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
            receipt: RefCell::default(),
        };
        fixture.save(&json!({"cwd":fixture.dir.path(),"mode":mode,"page_size":1}));
        fixture
    }

    fn save(&self, v: &Value) {
        fs::write(
            self.dir.path().join("thread.json"),
            serde_json::to_vec(v).unwrap(),
        )
        .unwrap();
    }

    fn profile(&self) -> Value {
        serde_json::from_slice(&fs::read(self.dir.path().join("thread.json")).unwrap()).unwrap()
    }

    fn command(&self) -> Command {
        let mut command = Command::new("python3");
        command
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_codex.py"))
            .env("TH_TEST_CODEX_DIR", self.dir.path());
        command
    }

    fn server(&self) -> Server {
        Server::open(
            &mut self.command(),
            Duration::from_secs(3),
            Duration::from_secs(1),
            Arc::default(),
            true,
        )
        .unwrap()
    }

    fn dispatch(&self, submitted: bool) -> Result<()> {
        let mut server = self.server();
        let data = inspect(&mut server, "thread")?.0;
        let delivery = Delivery {
            thread: "thread",
            account: &data.account,
            cwd: &data.cwd,
            attempt: "attempt",
            body: "one\ntwo 世界",
            submitted,
        };
        let result = dispatch(&mut server, &delivery, self);
        assert!(server.reaped);
        result
    }

    fn events(&self, key: &str) -> usize {
        fs::read_to_string(self.dir.path().join("thread.events.jsonl"))
            .unwrap()
            .lines()
            .filter(|line| serde_json::from_str::<Value>(line).unwrap()["method"] == key)
            .count()
    }
}

impl Journal for Fixture {
    fn lock(&self) -> Result<File> {
        // A parallel fork can briefly retain the previous descriptor until
        // exec. Use the same bounded destination lock as the worker.
        crate::daemon::guard(&self.dir.path().join("target.lock"))
    }

    fn check(&self) -> Result<()> {
        Ok(())
    }
    fn eligible(&self, attempt: &str, body: &str) -> bool {
        attempt == "eligible" && body == "earlier"
    }
    fn record(&self, stage: &str, native_id: Option<&str>, turn_id: Option<&str>) -> Result<()> {
        self.receipt
            .borrow_mut()
            .push(json!([stage, native_id, turn_id]));
        Ok(())
    }
}

#[test]
fn startup_denial_is_distinct_from_a_dropped_connection_and_redacted() {
    for (stderr, code) in [
        (
            "Error: Operation not permitted (os error 1)",
            "AGENT_HOST_PERMISSION_REQUIRED",
        ),
        (
            "Error: failed to initialize sqlite state runtime under private-path: attempt to write a readonly database",
            "AGENT_HOST_PERMISSION_REQUIRED",
        ),
        (
            "WARNING: could not create PATH aliases: Operation not permitted (os error 1)",
            "AGENT_HOST_DISCONNECTED",
        ),
        (
            "Error: failed to initialize sqlite state runtime under private-path: (code: 14) unable to open database file",
            "AGENT_HOST_STATE_UNAVAILABLE",
        ),
        ("unexpected EOF", "AGENT_HOST_DISCONNECTED"),
    ] {
        let child = "import sys;sys.stdin.readline();print('private-path',file=sys.stderr);print(sys.argv[1],file=sys.stderr);sys.exit(1)";
        let Err(err) = Server::open(
            Command::new("python3").args(["-c", child, stderr]),
            Duration::from_secs(3),
            Duration::from_secs(1),
            Arc::default(),
            true,
        ) else {
            panic!("bad host accepted")
        };
        assert_eq!(err.code, code);
        assert!(!err.response().to_string().contains("private-path"));
        if code == "AGENT_HOST_PERMISSION_REQUIRED" {
            assert_eq!(err.data["stage"], "host_initialize");
            assert_eq!(err.exit, 3);
        }
    }
}

#[test]
fn paused_stopped_and_replaced_inputs_cannot_authorize_work() {
    let mut turn = json!({
        "status":"interrupted","completedAt":null,
        "items":[{"type":"userMessage","clientId":"id",
                  "content":[{"type":"text","text":"request","text_elements":[]}]}]
    });
    let matches = |status, turn: &Value| {
        is_current(
            &json!({"status":status}),
            std::slice::from_ref(turn),
            "id",
            "request",
        )
    };
    let external = json!({"type":"notLoaded"});
    assert!(matches(external.clone(), &turn));
    assert!(!matches(json!({"type":"idle"}), &turn));
    turn["completedAt"] = json!(1);
    assert!(!matches(external, &turn));
    turn["status"] = json!("inProgress");
    turn["completedAt"] = Value::Null;
    let live = json!({"type":"active","activeFlags":[]});
    assert!(matches(live.clone(), &turn));
    assert!(!matches(
        json!({"type":"active","activeFlags":["waitingOnApproval"]}),
        &turn
    ));
    assert!(!matches(json!({"type":"active"}), &turn));
    turn["items"][0]["content"][0]["text"] = json!("changed");
    assert!(!matches(live, &turn));
}

#[test]
fn a_steer_belongs_to_the_same_turn_but_a_copy_in_a_later_turn_does_not() {
    let live = json!({"status":{"type":"active","activeFlags":[]}});
    let input = json!({"type":"userMessage", "clientId":"first", "content":[
        {"type":"text", "text":"exact", "text_elements":[]}
    ]});
    let turn = json!({"id":"a","status":"inProgress","items":[input,
        {"type":"userMessage", "clientId":null, "content":[]}
    ]});
    assert!(is_current(
        &live,
        std::slice::from_ref(&turn),
        "first",
        "exact"
    ));
    let mut copy = turn.clone();
    copy["id"] = json!("b");
    copy["items"][0]["clientId"] = json!("copy");
    assert!(!is_current(&live, &[copy, turn], "first", "exact"));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_requires_an_explicit_isolated_debug_fixture() {
    assert!(std::env::var_os("TH_TEST_CODEX_DIR").is_none());
    for delivery in [false, true] {
        let Err(error) = open(delivery) else {
            panic!("unqualified Codex host enabled")
        };
        assert_eq!(error.code, "AGENT_HOST_UNSUPPORTED");
    }
}

#[test]
fn invitation_verification_is_repeatable_and_never_starts_or_wakes_a_thread() {
    let f = Fixture::new("cold");
    let cwd = f.dir.path().canonicalize().unwrap();
    let account = read_account(&mut f.server()).unwrap();
    let check = |dir: &Path, user: &str, fixture: bool| {
        desktop::verify_target(&mut f.server(), "thread", dir, user, Some(1), fixture)
    };
    for _ in 0..2 {
        check(&cwd, &account, true).unwrap();
    }
    // The double deliberately lacks real Desktop proof.
    assert_eq!(
        check(&cwd, &account, false).unwrap_err().code,
        "AGENT_DESKTOP_REQUIRED"
    );
    assert_eq!(
        check(&cwd, "different", true).unwrap_err().code,
        "AGENT_HOST_MISMATCH"
    );
    assert_eq!(
        check(cwd.parent().unwrap(), &account, true)
            .unwrap_err()
            .code,
        "AGENT_HOST_MISMATCH"
    );
    let mut profile = f.profile();
    for (mode, code) in [
        ("archived", "AGENT_HOST_ARCHIVED"),
        ("stop", "AGENT_HOST_STOPPED"),
    ] {
        profile["mode"] = json!(mode);
        f.save(&profile);
        assert_eq!(check(&cwd, &account, true).unwrap_err().code, code);
    }
    profile["mode"] = json!("cold");
    profile["account"] = json!("different");
    f.save(&profile);
    assert_eq!(
        check(&cwd, &account, true).unwrap_err().code,
        "AGENT_HOST_MISMATCH"
    );
    for write in [
        "thread/start",
        "thread/queue/add",
        "thread/resume",
        "turn/start",
    ] {
        assert_eq!(f.events(write), 0);
    }
}

#[cfg(debug_assertions)]
#[test]
fn a_destination_lookup_accepts_other_desktop_callers_without_enrolling_them() {
    use std::{env, os::unix::fs::symlink};
    const THREAD: &str = "13c7411d-10fd-4541-9941-5b24eaf5bd2a";
    let fake = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_codex.py"));
    if env::var_os("TH_TEST_DESKTOP_LOOKUP").is_some() {
        let cwd = crate::workspace::home().unwrap();
        assert_eq!(
            env::var_os("TH_TEST_CODEX_DIR").as_deref(),
            Some(cwd.as_os_str())
        );
        assert_eq!(
            cwd.join(".local/bin/codex").canonicalize().unwrap(),
            fake.canonicalize().unwrap()
        );
        let account = desktop_account().unwrap();
        verify_desktop_destination(THREAD, &cwd, &account).unwrap();
        // The parent still needs its own native provenance after opening
        // the other desktop's App Server.
        assert!(
            env::var_os("CLAUDECODE").is_some() || env::var_os("ANTIGRAVITY_PROJECT_ID").is_some()
        );
        assert!(verify_desktop(THREAD, &cwd, &account, 1).is_err());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    fs::create_dir_all(cwd.join(".local/bin")).unwrap();
    symlink(fake, cwd.join(".local/bin/codex")).unwrap();
    fs::create_dir(cwd.join("codex-profile")).unwrap();
    fs::write(
        cwd.join(format!("{THREAD}.json")),
        json!({"cwd":cwd}).to_string(),
    )
    .unwrap();
    let name = std::thread::current().name().unwrap().to_owned();
    for (key, value) in [("CLAUDECODE", "1"), ("ANTIGRAVITY_PROJECT_ID", "project")] {
        let output = Command::new(env::current_exe().unwrap())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &cwd)
            .env("TH_TEST_CODEX_DIR", &cwd)
            .env("TH_TEST_DESKTOP_LOOKUP", "1")
            .env("CODEX_HOME", cwd.join("codex-profile"))
            .env("CLAUDE_CONFIG_DIR", "unrelated-profile")
            .env("ANTHROPIC_BASE_URL", "https://example.invalid")
            .env("AGY_TEST_MARKER", "synthetic")
            .env(key, value)
            .args(["--exact", &name])
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "failed for {key}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an explicitly selected test registration and signed-in Codex Desktop"]
fn selected_live_desktop_destination() {
    use crate::agent::{endpoint::Host, store::Registry};
    use std::env;

    assert!(env::var_os("TH_TEST_CODEX_DIR").is_none());
    let id = env::var("TH_QA_CODEX_PEER").expect("select a registered test peer");
    let cwd = PathBuf::from(env::var_os("TH_QA_CWD").expect("select a test project"));
    assert!(cwd.is_absolute() && cwd.is_dir() && cwd.parent().is_some());
    let registry = Registry::load().unwrap();
    let target = registry
        .peers
        .iter()
        .find(|p| p.profile.peer_id == id)
        .unwrap();
    let binding = &target.binding;
    assert!(target.teams.is_empty() && matches!(binding.host, Host::Codex));
    assert!(binding.cwd == cwd && binding.project == cwd);
    verify_desktop_destination(&binding.thread, &cwd, &binding.account).unwrap();
}

#[test]
fn a_transient_account_read_is_bounded_and_never_repeats_a_write() {
    let f = Fixture::new("cold");
    let mut data = f.profile();
    data["transient_reads"] = json!(1);
    f.save(&data);
    let mut server = f.server();
    assert!(inspect(&mut server, "thread").is_ok());
    assert_eq!(f.profile()["transient_reads"], 0);
    data["transient_reads"] = json!(3);
    f.save(&data);
    let Err(e) = inspect(&mut server, "thread") else {
        panic!("repeated internal failure must block account verification");
    };
    assert_eq!(e.code, "AGENT_HOST_RPC_FAILED");
    assert_eq!(e.data["method"], "account/read");
    assert_eq!(e.data["rpc_code"], -32603);
    assert!(!e.response().to_string().contains("private host detail"));
    assert_eq!(f.profile()["transient_reads"], 1);
    assert_eq!(f.events("thread/queue/add"), 0);
    assert_eq!(f.events("thread/resume"), 0);
}

#[test]
fn incomplete_routing_shares_the_account_retry_budget() {
    let f = Fixture::new("cold");
    let mut profile = f.profile();
    let expected = identity(&mut f.server(), "thread").unwrap();
    profile["missing_routes"] = json!(1);
    f.save(&profile);
    assert_eq!(identity(&mut f.server(), "thread").unwrap(), expected);
    for errors in [0, 1] {
        profile["missing_routes"] = json!(3);
        profile["transient_reads"] = json!(errors);
        f.save(&profile);
        let mut server = f.server();
        let err = identity(&mut server, "thread").unwrap_err();
        assert_eq!(err.code, "AGENT_HOST_ROUTING_UNAVAILABLE");
        assert!(server.account.is_none());
        assert_eq!(f.profile()["missing_routes"], 1 + errors);
    }
}

#[test]
fn late_route_discovery_rechecks_without_replaying_queue_writes() {
    for changed in [false, true] {
        let f = Fixture::new("cold");
        let mut profile = f.profile();
        profile["notify"] = json!("thread/queue/add");
        if changed {
            profile["changed"] = json!("chatgptAccountId");
        }
        f.save(&profile);
        let result = f.dispatch(false);
        if changed {
            assert_eq!(result.unwrap_err().code, "AGENT_HOST_MISMATCH");
            assert_eq!(f.events("thread/resume"), 0);
        } else {
            result.unwrap();
            assert_eq!(f.events("thread/resume"), 1);
        }
        assert_eq!(f.events("thread/queue/add"), 1);
    }
}

#[test]
fn a_writer_handoff_still_requires_the_original_account_after_route_discovery() {
    for (mode, changed, expected) in [
        ("writer", "", None),
        ("writer", "chatgptAccountId", Some("AGENT_HOST_MISMATCH")),
        ("writer", "repeat", Some("AGENT_HOST_MISMATCH")),
        ("unknown", "", Some("AGENT_HOST_RPC_FAILED")),
        ("unknown", "user", Some("AGENT_HOST_MISMATCH")),
    ] {
        let f = Fixture::new(mode);
        let mut profile = f.profile();
        profile["notify"] = json!("thread/resume");
        profile["changed"] = json!(changed);
        f.save(&profile);
        let result = f.dispatch(false);
        assert_eq!(result.as_ref().err().map(|e| e.code.as_str()), expected);
        assert_eq!(f.events("thread/queue/add"), 1);
        assert_eq!(f.events("thread/resume"), 1);
        assert_eq!(f.receipt.borrow().last().unwrap()[0], "queued");
    }
}

#[test]
fn malformed_resume_replies_never_trigger_another_rpc() {
    let writer = json!({"code":-32600, "message":"thread thread already has an active writer"});
    for reply in [
        json!({"error":null}),
        json!({"error":{"code":-32600}}),
        json!({"error":{"message":"missing code"}}),
        json!({"result":{}, "error":writer}),
    ] {
        let f = Fixture::new("cold");
        let mut profile = f.profile();
        profile["notify"] = json!("thread/resume");
        profile["changed"] = json!("user");
        profile["resume_reply"] = reply;
        f.save(&profile);
        assert_eq!(
            f.dispatch(false).unwrap_err().code,
            "AGENT_HOST_UNSUPPORTED"
        );
        assert_eq!(f.events("thread/queue/add"), 1);
        assert_eq!(f.events("thread/resume"), 1);
    }
}

#[test]
fn cold_delivery_waits_past_idle_and_reconciles_the_exact_turn() {
    let fixture = Fixture::new("lag");
    fixture.dispatch(false).unwrap();
    fixture.dispatch(true).unwrap();
    let records = fixture.receipt.borrow();
    assert_eq!(records[0][0], "submitting");
    assert_eq!(records[1][0], "queued");
    assert!(records[1][1].is_string());
    assert_eq!(records[2][0], "completed");
    assert_eq!(records[3][2], records[2][2]);
    assert_eq!(fixture.events("thread/queue/add"), 1);
    assert_eq!(fixture.events("thread/resume"), 1);
    assert_eq!(fixture.events("thread/queue/start"), 0);
}

#[test]
fn an_observed_active_turn_can_outlast_the_initial_window() {
    let fixture = Fixture::new("slow");
    let mut server = fixture.server();
    let data = inspect(&mut server, "thread").unwrap().0;
    let delivery = Delivery {
        thread: "thread",
        cwd: &data.cwd,
        account: &data.account,
        attempt: "attempt",
        body: "request",
        submitted: false,
    };
    // The first wait spans this abbreviated remaining budget. The peer
    // finishes on the third read, after two bounded observation waits.
    server.deadline = Instant::now() + Duration::from_millis(350);
    dispatch(&mut server, &delivery, &fixture).unwrap();
    assert!(server.reaped);
    assert_eq!(fixture.receipt.borrow().last().unwrap()[0], "completed");
    assert_eq!(fixture.events("thread/queue/add"), 1);
    assert_eq!(fixture.events("turn/interrupt"), 0);
}

#[test]
fn an_unchanged_snapshot_cannot_renew_a_stalled_owner_forever() {
    let f = Fixture::new("cold");
    let mut server = f.server();
    let start = Instant::now();
    server.extend("thread", "active", start).unwrap();
    let result = server.extend("thread", "active", start + Duration::from_mins(30));
    assert_eq!(result.unwrap_err().code, "AGENT_HOST_TIMEOUT");
}

#[test]
fn independent_reader_tracks_an_unfinished_snapshot_without_resuming_it() {
    for status in ["completed", "interrupted"] {
        let f = Fixture::new("cold");
        let mut data = f.profile();
        data["turns"] = json!([{"id":"hot", "status":"interrupted", "completedAt":null, "itemsView":"full", "items":[
            {"type":"userMessage","clientId":"attempt","content":[{"type":"text","text":"one\ntwo 世界","text_elements":[]}]}]}]);
        f.save(&data);
        f.dispatch(true).unwrap();
        assert_eq!(f.receipt.borrow().last().unwrap()[0], "running");
        data["turns"][0]["status"] = json!(status);
        data["turns"][0]["completedAt"] = json!(1);
        f.save(&data);
        let finish = f.dispatch(true);
        if status == "completed" {
            finish.unwrap();
            assert_eq!(f.receipt.borrow().last().unwrap()[0], "completed");
        } else {
            assert_eq!(finish.unwrap_err().code, "AGENT_HOST_STOPPED");
            assert_eq!(f.receipt.borrow().last().unwrap()[0], "stopped");
        }
        assert_eq!(f.events("thread/queue/add"), 0);
        assert_eq!(f.events("thread/resume"), 0);
        assert_eq!(f.events("turn/interrupt"), 0);
    }
}

#[test]
fn a_live_owner_can_consume_the_item_during_admission() {
    let f = Fixture::new("dequeue");
    f.dispatch(false).unwrap();
    assert_eq!(f.receipt.borrow().last().unwrap()[0], "running");
    assert_eq!(f.events("thread/queue/add"), 1);
    assert_eq!(f.events("thread/resume"), 0);
}

#[test]
fn a_late_reply_must_match_the_original_finished_turn() {
    let f = Fixture::new("cold");
    f.dispatch(false).unwrap();
    let mut data = f.profile();
    let id = data["turns"][0]["id"].as_str().unwrap().to_owned();
    data["turns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"new", "status":"completed","itemsView":"full","items":[]}));
    f.save(&data);
    let mut server = f.server();
    let (verified, info) = inspect(&mut server, "thread").unwrap();
    let d = Delivery {
        thread: "thread",
        cwd: &verified.cwd,
        account: &verified.account,
        attempt: "attempt",
        body: "one\ntwo 世界",
        submitted: true,
    };
    assert_eq!(
        reply_evidence(&mut server, &info, &d, Some(&id))
            .unwrap()
            .as_ref(),
        Some(&id)
    );
    assert!(
        reply_evidence(&mut server, &info, &d, Some("other"))
            .unwrap()
            .is_none()
    );
    data["turns"][0]["status"] = json!("interrupted");
    data["turns"][0]["completedAt"] = Value::Null;
    f.save(&data);
    assert!(
        reply_evidence(&mut server, &info, &d, Some(&id))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.dispatch(true).unwrap_err().code,
        "AGENT_OUTCOME_UNCERTAIN"
    );
    assert_eq!(f.events("thread/queue/add"), 1);
    assert_eq!(f.events("thread/resume"), 1);
}

#[test]
fn queue_support_is_limited_to_verified_host_builds() {
    let fixture = Fixture::new("cold");
    for (version, supported) in [
        ("0.179.0-alpha.5.1", true),
        ("0.180.0-alpha.5", true),
        ("0.180.0-alpha.5.1", true),
        ("0.180.0-alpha.5.2", false),
    ] {
        let result = Server::open(
            fixture.command().env("TH_TEST_CODEX_VERSION", version),
            Duration::from_secs(3),
            Duration::from_secs(1),
            Arc::default(),
            true,
        );
        match result {
            Ok(_) => assert!(supported, "unverified host {version} accepted"),
            Err(e) => {
                assert_eq!(e.code, "AGENT_HOST_UNSUPPORTED");
                assert!(!supported, "verified host {version} rejected");
            }
        }
    }
}

#[test]
fn account_verification_has_its_own_budget_before_admission() {
    let f = Fixture::new("cold");
    let mut server = f.server();
    let data = inspect(&mut server, "thread").unwrap().0;
    let mut profile = f.profile();
    profile["account_delay"] = json!(5.2);
    f.save(&profile);
    let d = Delivery {
        thread: "thread",
        cwd: &data.cwd,
        account: &data.account,
        attempt: "slow-verification",
        body: "request",
        submitted: false,
    };
    server.deadline = Instant::now() + Duration::from_secs(10);
    dispatch(&mut server, &d, &f).unwrap();
    assert!(server.reaped);
    assert_eq!(f.events("thread/queue/add"), 1);
    assert_eq!(f.events("thread/resume"), 1);
}

#[test]
fn protocol_and_destination_guards_precede_submission() {
    let f = Fixture::new("cold");
    let Err(e) = Server::open(
        f.command().env("TH_TEST_CODEX_VERSION", "unverified"),
        Duration::from_secs(3),
        Duration::from_secs(1),
        Arc::default(),
        true,
    ) else {
        panic!("unrecognized host accepted")
    };
    assert_eq!(e.code, "AGENT_HOST_UNSUPPORTED");
    let mut server = f.server();
    let data = inspect(&mut server, "thread").unwrap().0;
    let d = Delivery {
        thread: "thread",
        cwd: &data.cwd,
        account: "another",
        attempt: "attempt",
        body: "request",
        submitted: false,
    };
    assert_eq!(
        dispatch(&mut server, &d, &f).unwrap_err().code,
        "AGENT_HOST_MISMATCH"
    );
    assert_eq!(f.events("thread/queue/add"), 0);
    for (mode, expected) in [
        ("archived", "AGENT_HOST_ARCHIVED"),
        ("conflict", "AGENT_HOST_ARCHIVED"),
        ("account-update", "AGENT_HOST_MISMATCH"),
        ("stop", "AGENT_HOST_STOPPED"),
        ("backlog", "AGENT_HOST_BACKLOG"),
    ] {
        let f = Fixture::new(mode);
        assert_eq!(f.dispatch(false).unwrap_err().code, expected);
        assert_eq!(f.events("thread/queue/add"), 0);
        assert_eq!(f.events("thread/resume"), 0);
    }
}

#[test]
fn account_change_after_a_write_blocks_resume() {
    let f = Fixture::new("account-update-queued");
    assert_eq!(f.dispatch(false).unwrap_err().code, "AGENT_HOST_MISMATCH");
    assert_eq!(f.events("thread/queue/add"), 1);
    assert_eq!(f.events("thread/resume"), 0);
}

#[test]
fn guard_all_pages_again_before_resume() {
    let f = Fixture::new("interleave");
    assert_eq!(f.dispatch(false).unwrap_err().code, "AGENT_HOST_BACKLOG");
    assert_eq!(f.events("thread/queue/list"), 3);
    assert_eq!(f.events("thread/resume"), 0);
    assert_eq!(f.profile()["queue"].as_array().unwrap().len(), 2);
    assert!(f.receipt.borrow()[1][1].is_string());
}

#[test]
fn eligible_items_keep_their_order_across_queue_pages() {
    let f = Fixture::new("cold");
    let mut data = f.profile();
    data["queue"] = json!([{
        "id":"saved", "clientUserMessageId":"eligible",
        "input":[{"type":"text", "text":"earlier", "text_elements":[]}]
    }]);
    f.save(&data);
    f.dispatch(false).unwrap();
    let observed = f.profile();
    let turns = observed["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["items"][0]["clientId"], "eligible");
    assert_eq!(turns[1]["items"][0]["clientId"], "attempt");
    assert_eq!(f.receipt.borrow().last().unwrap()[2], turns[1]["id"]);
    assert_eq!(f.events("thread/queue/add"), 1);
}

#[test]
fn an_earlier_turn_id_cannot_be_new_completion_evidence() {
    let f = Fixture::new("reuse");
    let mut data = f.profile();
    data["turns"] = json!([{"id":"prior","status":"completed","itemsView":"full","items":[]}]);
    f.save(&data);
    assert_eq!(
        f.dispatch(false).unwrap_err().code,
        "AGENT_OUTCOME_UNCERTAIN"
    );
    assert_eq!(f.receipt.borrow().last().unwrap()[0], "queued");
    assert_eq!(f.events("turn/interrupt"), 0);
}

#[test]
fn a_live_turn_and_only_the_exact_writer_response_can_keep_the_handoff() {
    for mode in ["busy", "writer", "unknown"] {
        let f = Fixture::new(mode);
        let result = f.dispatch(false);
        if mode == "unknown" {
            let error = result.unwrap_err();
            assert_eq!(error.code, "AGENT_HOST_RPC_FAILED");
            assert_eq!(error.data["method"], "thread/resume");
            assert_eq!(error.data["rpc_code"], -32600);
        } else {
            result.unwrap();
        }
        assert_eq!(f.events("thread/resume"), usize::from(mode != "busy"));
        assert_eq!(f.receipt.borrow().last().unwrap()[0], "queued");
        assert_eq!(f.events("thread/queue/add"), 1);
        assert_eq!(f.events("turn/interrupt"), 0);
    }
}

#[test]
fn lost_receipt_reuses_native_item_but_no_item_is_not_evidence_of_loss() {
    let f = Fixture::new("lost");
    assert_eq!(
        f.dispatch(false).unwrap_err().code,
        "AGENT_HOST_DISCONNECTED"
    );
    let mut state = f.profile();
    state["mode"] = json!("cold");
    f.save(&state);
    f.dispatch(true).unwrap();
    assert_eq!(f.events("thread/queue/add"), 1);
    assert_eq!(f.profile()["turns"].as_array().unwrap().len(), 1);
    let missing = Fixture::new("cold");
    assert_eq!(
        missing.dispatch(true).unwrap_err().code,
        "AGENT_OUTCOME_UNCERTAIN"
    );
    assert_eq!(missing.events("thread/queue/add"), 0);
}

#[test]
fn pending_approval_is_durable_before_interrupting_our_own_turn() {
    let f = Fixture::new("approval");
    assert_eq!(f.dispatch(false).unwrap_err().code, "AGENT_HOST_APPROVAL");
    let records = f.receipt.borrow();
    let last = records.last().unwrap();
    assert_eq!(last[0], "pending_approval");
    assert_eq!(last[2], f.profile()["turns"][0]["id"]);
    assert_eq!(f.events("turn/interrupt"), 1);
    assert_eq!(f.profile()["turns"][0]["status"], "interrupted");
}

#[test]
fn shutdown_while_a_turn_is_open_reaps_only_the_owned_server() {
    let f = Fixture::new("running");
    let stopping = Arc::new(AtomicBool::new(false));
    let mut server = Server::open(
        &mut f.command(),
        Duration::from_secs(5),
        Duration::from_secs(1),
        stopping.clone(),
        true,
    )
    .unwrap();
    let data = inspect(&mut server, "thread").unwrap().0;
    let path = f.dir.path().join("thread.json");
    let signal = std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            if fs::read_to_string(&path).unwrap().contains("inProgress") {
                break;
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(20));
        }
        stopping.store(true, std::sync::atomic::Ordering::Release);
    });
    let d = Delivery {
        thread: "thread",
        cwd: &data.cwd,
        account: &data.account,
        attempt: "attempt",
        body: "request",
        submitted: false,
    };
    let result = dispatch(&mut server, &d, &f);
    signal.join().unwrap();
    assert!(server.reaped);
    assert_eq!(result.unwrap_err().code, "AGENT_HOST_PAUSED");
    assert_eq!(f.events("turn/interrupt"), 0);
    assert_eq!(f.events("thread/queue/add"), 1);
}
