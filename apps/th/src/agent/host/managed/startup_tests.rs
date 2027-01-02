use super::*;

// Private stdio host. Record a start before delaying its response. A retry
// or a turn after a rejected start is visible independently of the caller.
const HOST: &str = r"
import json, sys, time
mode = sys.argv[1]
opened = False
for line in sys.stdin:
    q = json.loads(line)
    if 'id' not in q: continue
    m = q['method']
    with open('requests', 'a') as f: print(m, file=f)
    if m == 'initialize':
        result = dict(userAgent='th/0.180.0-alpha.5.1 test', platformFamily='unix', platformOs='macos')
    elif m == 'account/read':
        if opened and mode == 'routing': time.sleep(8)
        result = dict(userId='test',account=dict(type='chatgpt',planType='pro'),
            workspaceRouting=dict(chatgptAccountId='test',backendOrigin='https://chatgpt.com'))
    elif m == 'account/rateLimits/read':
        result = dict(accountId='test',ordinaryUsageAllowed=True,rateLimits=dict(limitId='codex',
            planType='pro',spendControlReached=False,primary=dict(usedPercent=1,resetsAt=int(time.time())+60),
            credits=dict(hasCredits=False,unlimited=False,balance='0')))
    elif m == 'thread/start':
        assert q['params']['ephemeral'] and q['params']['isolatedDynamicTools']
        opened = True
        if mode == 'routing':
            print(json.dumps(dict(method='account/updated',params=dict(reason='workspaceRoutingReady',authMode='chatgpt'))),flush=True)
        elif mode == 'notifications':
            for _ in range(120):
                print(json.dumps(dict(method='thread/status/changed',params={})),flush=True)
                time.sleep(0.025)
        elif not mode.startswith('{'):
            time.sleep(float(mode))
        tid = '592fa395-6b4a-4d30-9ff2-867ac8ddd158'
        thread = dict(id=tid,sessionId=tid,cwd=q['params']['cwd'],ephemeral=True,
                      status=dict(type='idle'),preview='',turns=[])
        if mode.startswith('{'): thread.update(json.loads(mode))
        result = dict(model='test', modelProvider='openai', approvalPolicy='never',thread=thread,
            isolatedDynamicTools=True,sandbox=dict(type='readOnly',networkAccess=False))
    elif m == 'mcpServerStatus/list':
        result = dict(data=[],nextCursor=None)
    else: raise AssertionError(m)
    print(json.dumps(dict(id=q['id'],result=result)),flush=True)
";

fn fixture(mode: &str) -> (Connection, Request) {
    let base = tempfile::tempdir().unwrap();
    let cwd = base.path().join("work");
    fs::create_dir(&cwd).unwrap();
    let mut cmd = Command::new("python3");
    cmd.current_dir(&cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args(["-IB", "-c", HOST, mode]);
    let mut server = Server::open(
        &mut cmd,
        Duration::from_secs(15),
        Duration::from_secs(1),
        Arc::default(),
        true,
    )
    .unwrap();
    let (account, subscription) = eligible(&mut server).unwrap();
    let req = serde_json::from_value(json!({
        "request_id":"017b23a2-7143-4321-823a-c1951afaba35","provider":"codex","goal":"Check",
        "material":"Zero","timeout":15,"binary":"/codex","profile":"/state"
    }))
    .unwrap();
    let identity = Authority {
        account,
        executable: String::new(),
        runtime: server.runtime.clone(),
        config: String::new(),
        subscription,
        model: "test".into(),
    };
    (
        Connection {
            server,
            identity,
            base,
        },
        req,
    )
}

fn calls(c: &Connection, method: &str) -> usize {
    fs::read_to_string(c.base.path().join("work/requests"))
        .unwrap()
        .lines()
        .filter(|s| *s == method)
        .count()
}

#[test]
fn a_slow_review_thread_starts_once_and_revalidates_eligibility() {
    let (mut conn, req) = fixture("5.5");
    let until = conn.server.deadline;
    let session = create(&mut conn, &req, until, &|| false).unwrap();
    assert_eq!(session, "592fa395-6b4a-4d30-9ff2-867ac8ddd158");
    assert_eq!(calls(&conn, "thread/start"), 1);
    assert_eq!(calls(&conn, "mcpServerStatus/list"), 1);
    assert_eq!(calls(&conn, "account/rateLimits/read"), 2);
    assert_eq!(calls(&conn, "turn/start"), 0);
}

#[test]
fn only_managed_start_may_spend_the_remaining_setup_budget() {
    let (mut conn, _) = fixture("5.5");
    let input =
        json!({"ephemeral":true,"isolatedDynamicTools":true,"cwd":conn.base.path().join("work")});
    let err = conn.server.call("thread/start", input).unwrap_err();
    assert_eq!(err.code, "AGENT_HOST_TIMEOUT");
    assert_eq!(calls(&conn, "thread/start"), 1);
    assert_eq!(calls(&conn, "turn/start"), 0);
}

#[test]
fn the_first_deadline_wins_even_when_notifications_keep_arriving() {
    for short_request in [false, true] {
        let (mut conn, req) = fixture("notifications");
        let start = Instant::now();
        let budget = start + Duration::from_millis(350);
        let limit = if short_request {
            budget
        } else {
            conn.server.deadline = budget;
            start + Duration::from_secs(12)
        };
        let err = create(&mut conn, &req, limit, &|| false).unwrap_err();
        assert_eq!(err.code, "JOB_THREAD_TIMEOUT");
        assert_eq!(conn.server.deadline, budget);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(calls(&conn, "thread/start"), 1);
        assert_eq!(calls(&conn, "mcpServerStatus/list"), 0);
        assert_eq!(calls(&conn, "turn/start"), 0);
    }
}

#[test]
fn a_stop_during_start_returns_without_waiting_for_the_silent_provider() {
    let (mut conn, req) = fixture("8");
    let log = conn.base.path().join("work/requests");
    let stopped = || {
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .any(|m| m == "thread/start")
    };
    let start = Instant::now();
    let deadline = conn.server.deadline;
    let err = create(&mut conn, &req, deadline, &stopped).unwrap_err();
    assert_eq!(err.code, "JOB_START_STOPPED");
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(calls(&conn, "thread/start"), 1);
    assert_eq!(calls(&conn, "turn/start"), 0);
    assert_eq!(calls(&conn, "mcpServerStatus/list"), 0);
    assert!(conn.server.close());
}

#[test]
fn stopped_or_expired_work_cannot_open_a_thread() {
    for stopped in [false, true] {
        let (mut conn, req) = fixture("0");
        let deadline = if stopped {
            conn.server.deadline
        } else {
            Instant::now()
        };
        let err = create(&mut conn, &req, deadline, &|| stopped).unwrap_err();
        assert_eq!(
            err.code,
            if stopped {
                "JOB_START_STOPPED"
            } else {
                "JOB_THREAD_TIMEOUT"
            }
        );
        assert!(conn.server.close());
        assert_eq!(calls(&conn, "thread/start"), 0);
        assert_eq!(calls(&conn, "turn/start"), 0);
    }
}

#[test]
fn reject_a_fork_or_existing_context_before_sending_any_material() {
    for unexpected in [
        json!({"forkedFromId":"source"}),
        json!({"parentThreadId":"parent"}),
        json!({"attachedToThreadId":"other"}),
        json!({"sessionId":"other"}),
        json!({"preview":"previous input"}),
        json!({"turns":[{"id":"existing"}]}),
        json!({"turns":null}),
        json!({"status":{"type":"active"}}),
    ] {
        let (mut conn, req) = fixture(&unexpected.to_string());
        let deadline = conn.server.deadline;
        let err = create(&mut conn, &req, deadline, &|| false).unwrap_err();
        assert_eq!(err.code, "JOB_ROUTE_UNAVAILABLE", "{unexpected}");
        assert_eq!(calls(&conn, "thread/start"), 1);
        assert_eq!(calls(&conn, "mcpServerStatus/list"), 0);
        assert_eq!(calls(&conn, "turn/start"), 0);
    }
}

#[test]
fn cancellation_reaches_the_routing_recheck_during_thread_start() {
    let (mut conn, req) = fixture("routing");
    let log = conn.base.path().join("work/requests");
    let stop = || {
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|m| *m == "account/read")
            .count()
            == 3
    };
    let start = Instant::now();
    let deadline = conn.server.deadline;
    let error = create(&mut conn, &req, deadline, &stop).unwrap_err();
    assert_eq!(error.code, "JOB_START_STOPPED");
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(calls(&conn, "thread/start"), 1);
    assert_eq!(calls(&conn, "mcpServerStatus/list"), 0);
    assert_eq!(calls(&conn, "turn/start"), 0);
}
