//! Use the real CLI, authenticated service and disposable key store. Never
//! start a daemon in the test user's session.
use super::*;

const MARKER: &str = "papaya sorbet";
const TASK: &str = "task/check";
const REVIEW: &[&str] = &["schedule", "run", TASK, "--with-secrets", "--review"];
const RUN: &[&str] = &["schedule", "run", TASK, "--with-secrets", "--apply"];

fn set(user: &Profile, name: &str, text: &str) {
    let reply = user.secret_json(
        0,
        &["secret", "set", name, "--stdin", "--apply"],
        Some(text),
    );
    assert_eq!(reply["data"]["local_updated"], true);
}

fn check(user: &Profile, args: &[&str]) -> Value {
    let reply = user.secret_json(0, args, None);
    assert!(!reply.to_string().contains(MARKER));
    reply["data"].clone()
}

// Grant access to a verified empty table, with the user daemon stopped.
fn empty_grant(user: &Profile) {
    let task = check(
        user,
        &[
            "schedule",
            "add",
            "timer",
            "--cron",
            "0 9 * * *",
            "--",
            "true",
        ],
    );
    let dir = user
        .home
        .path()
        .join(".th/schedules")
        .join(task["local_id"].as_str().unwrap());
    let path = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let grant = check(
        user,
        &["schedule", "enable", "timer", "--with-secrets", "--apply"],
    );
    assert_eq!(grant["secrets"]["names"], json!([]));
    assert_eq!(grant["enabled"], true);
    let saved = fs::read_to_string(&path).unwrap();
    let status = check(user, &["schedule", "status", "timer"]);
    assert_eq!(status["approval"], "current");
    assert_eq!(status["dispatch"], "pending");
    let locked = user
        .secret_cli()
        .env_remove("TH_TEST_SECRETS_KEY")
        .args(["--json", "schedule", "status", "timer"])
        .output()
        .unwrap();
    assert!(locked.status.success());
    let reply: Value = serde_json::from_slice(&locked.stdout).unwrap();
    assert_eq!(reply["data"]["approval"], "blocked");
    let blocker = &reply["data"]["blockers"][0];
    assert_eq!(blocker["code"], "SECRETS_KEYSTORE_LOCKED");
    assert_eq!(
        blocker["next_command"],
        json!([
            "th",
            "--workspace",
            user.root.canonicalize().unwrap(),
            "sync"
        ])
    );
    assert!(blocker["message"].as_str().unwrap().contains("Keychain"));
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    let sync = check(user, &["sync"]);
    assert_eq!(sync["secrets"]["schedules"][0]["status"], "current");
    assert_eq!(fs::read_to_string(path).unwrap(), saved);
}

fn check_paused(user: &Profile) {
    let sync = check(user, &["sync"]);
    assert_eq!(sync["changed"], false);
    let timer = &sync["secrets"]["schedules"][0];
    assert_eq!(timer["task"], "timer");
    assert_eq!(timer["status"], "paused");
    assert_eq!(timer["code_changed"], false);
    assert_eq!(
        timer["secrets"]["added"],
        json!(["TIMER_EMPTY", "TIMER_VALUE"])
    );
    assert!(
        timer["next_command"]
            .as_array()
            .unwrap()
            .contains(&json!("--with-secrets"))
    );
    let status = check(user, &["schedule", "status", "timer"]);
    assert_eq!(status["approval"], "stale");
    assert_eq!(status["dispatch"], "blocked");
}

fn check_run(user: &Profile) {
    let plain = check(user, &["schedule", "run", TASK, "--apply"]);
    assert_eq!(plain["summary"], "ordinary");
    assert!(plain.get("secrets").is_none());
    let review = check(user, REVIEW);
    let scope = &review["plan"]["secrets"];
    assert_eq!(scope["team"], "demo");
    assert_eq!(scope["names"], json!(["TIMER_EMPTY", "TIMER_VALUE"]));
    assert!(!review.to_string().contains(MARKER));
    let token = review["review_id"].as_str().unwrap();
    let run = check(user, &["schedule", "run", "--confirm", token]);
    assert_eq!(run["findings"], 2);
    assert!(run.get("summary").is_none());
    assert_eq!(run["secrets"]["delivery"], "delivered");
    assert_eq!(run["secrets"]["revision"], scope["revision"]);
    let history = check(user, &["schedule", "logs", TASK]);
    assert_eq!(history["items"][0]["run_id"], run["run_id"]);
    assert!(history["items"][0].get("summary").is_none());
    assert_eq!(history["items"][1]["summary"], "ordinary");
    assert_eq!(check(user, &["schedule", "status", TASK])["enabled"], false);
    for args in [
        RUN,
        &["schedule", "enable", TASK, "--with-secrets", "--review"],
    ] {
        let lock = user
            .secret_cli()
            .env_remove("TH_TEST_SECRETS_KEY")
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&lock.stdout).unwrap();
        assert_eq!(reply["code"], "SECRETS_KEYSTORE_LOCKED");
        let message = reply["message"].as_str().unwrap();
        assert!(message.contains("th sync") && message.contains("upgrade"));
    }
    assert_eq!(check(user, &["schedule", "logs", TASK])["total_items"], 2);
}

fn check_revocation(user: &Profile, state: &State) {
    let old = check(user, REVIEW);
    state.demoted.store(true, Ordering::Release);
    let denied = check(user, &["sync"]);
    let status = &denied["secrets"]["schedules"][0];
    assert_eq!(status["status"], "blocked");
    assert!(!status.to_string().contains("TIMER_VALUE"));
    let review = user.secret_json(3, RUN, None);
    assert_eq!(review["code"], "SECRETS_ACCESS_DENIED");
    state.demoted.store(false, Ordering::Release);
    let restored = check(user, &["sync"]);
    let status = &restored["secrets"]["schedules"][0];
    assert_eq!(status["status"], "paused");
    assert_eq!(status["secrets"]["binding_changed"], true);
    let current = check(user, REVIEW);
    assert_eq!(
        old["plan"]["secrets"]["names"],
        current["plan"]["secrets"]["names"]
    );
    assert_ne!(old["plan"]["fingerprint"], current["plan"]["fingerprint"]);
    let token = old["review_id"].as_str().unwrap();
    let denied = user.secret_json(4, &["schedule", "run", "--confirm", token], None);
    assert_eq!(denied["code"], "SCHEDULE_REVIEW_REQUIRED");
}

fn check_rotations(user: &Profile) {
    let first = check(user, REVIEW);
    set(user, "TIMER_VALUE", "new sample");
    let rotated = check(user, REVIEW);
    let fingerprint = &rotated["plan"]["fingerprint"];
    assert_eq!(first["plan"]["fingerprint"], *fingerprint);
    assert_ne!(
        first["plan"]["secrets"]["revision"],
        rotated["plan"]["secrets"]["revision"]
    );
    assert_eq!(check(user, RUN)["findings"], 2);

    // Recreate the same name between observations with the same value and no
    // file changes. A review approving the original identity cannot run it.
    let impact = check(user, &["secret", "delete", "TIMER_VALUE", "--apply"]);
    assert_eq!(impact["affected_tasks"], json!(["timer"]));
    let deleted = check(user, REVIEW);
    assert_ne!(deleted["plan"]["fingerprint"], *fingerprint);
    set(user, "TIMER_VALUE", "new sample");
    let recreated = check(user, REVIEW);
    assert_eq!(
        rotated["plan"]["secrets"]["names"],
        recreated["plan"]["secrets"]["names"]
    );
    assert_ne!(recreated["plan"]["fingerprint"], *fingerprint);
    let token = rotated["review_id"].as_str().unwrap();
    let result = user.secret_json(4, &["schedule", "run", "--confirm", token], None);
    assert_eq!(result["code"], "SCHEDULE_REVIEW_REQUIRED");
    let token = recreated["review_id"].as_str().unwrap();
    set(user, "TIMER_ADDED", "sample");
    let result = user.secret_json(4, &["schedule", "run", "--confirm", token], None);
    assert_eq!(result["code"], "SCHEDULE_REVIEW_REQUIRED");
    assert_eq!(check(user, &["schedule", "logs", TASK])["total_items"], 3);
}

#[test]
#[ignore = "requires the debug th binary and loopback access"]
fn cli_to_service_schedule() {
    let (origin, state, worker) = start_server();
    let alex = Profile::new("alex", &origin);
    check(&alex, &["init", "project", "--team", "demo"]);
    check(&alex, &["sync"]);
    empty_grant(&alex);
    prepare_draft(&alex);
    let script = alex.root.join(".agents/skills/task/check.sh");
    fs::write(
        &script,
        r#"set -eu
test -n "$TH_RUN_ID"
test -z "${TH_TEST_SECRETS_KEY-}${TH_TEST_SESSION-}"
if test -z "${TIMER_VALUE+x}"; then
    test -z "${TIMER_EMPTY+x}"
    printf '{"findings":0,"summary":"ordinary"}'
else
    test -n "$TIMER_VALUE"
    test -z "$TIMER_EMPTY"
    printf '%s' "$TIMER_VALUE" >&2
    printf '{"findings":2,"summary":"%s"}' "$TIMER_VALUE"
fi
"#,
    )
    .unwrap();
    set(&alex, "TIMER_EMPTY", "");
    set(&alex, "TIMER_VALUE", MARKER);
    check_paused(&alex);
    check_run(&alex);
    check_rotations(&alex);
    check_revocation(&alex, &state);
    fs::write(script, "test -n \"$TIMER_VALUE\" && exit 17\n").unwrap();
    let failure = alex.secret_json(1, RUN, None);
    assert_eq!(failure["data"]["exit_code"], 17);
    assert_eq!(failure["data"]["secrets"]["delivery"], "delivered");
    stop_server(&origin, &state, worker);
}
