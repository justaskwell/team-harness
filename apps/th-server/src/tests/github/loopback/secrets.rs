//! Run the shipped CLI against the production HTTP routes with disposable
//! simulated Cell accounts, Git data and an encrypted loopback-only vault.
use super::*;

const TEST_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const TOKEN: &str = "synthetic-marker-98ab";

impl Profile {
    pub(super) fn secret_cli(&self) -> Command {
        let mut cmd = Command::new(&self.cli);
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TH_AUTO_UPDATE", "0")
            .env("TH_TEST_MANAGER", "/usr/bin/false")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("NO_PROXY", "127.0.0.1")
            .env("TH_TEST_SESSION", format!("binding.{}", self.user))
            .env("TH_TEST_CELL_API", &self.origin)
            .env("TH_TEST_SECRETS_KEY", TEST_KEY)
            .current_dir(if self.root.exists() {
                self.root.as_path()
            } else {
                self.home.path()
            });
        cmd
    }
    pub(super) fn secret_json(&self, expected: i32, args: &[&str], input: Option<&str>) -> Value {
        let mut cmd = self.secret_cli();
        let mut child = cmd
            .arg("--json")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(value) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(value.as_bytes())
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        for data in [&output.stdout, &output.stderr] {
            assert!(!data.windows(TOKEN.len()).any(|s| s == TOKEN.as_bytes()));
            assert!(
                !data
                    .windows(TEST_KEY.len())
                    .any(|s| s == TEST_KEY.as_bytes())
            );
        }
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            panic!(
                "invalid JSON for {args:?}, {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        assert_eq!(output.status.code(), Some(expected), "{args:?} {reply}");
        reply
    }
    fn set_entry(&self, name: &str, value: &str, expected: i32) -> Value {
        self.secret_json(
            expected,
            &["secret", "set", name, "--stdin", "--apply"],
            Some(value),
        )
    }
    fn init_team(&self) -> Value {
        self.secret_json(0, &["init", "project", "--team", "demo"], None)["data"]["secrets"].clone()
    }
    fn dry_run(&self, expected: i32) -> Value {
        self.secret_json(expected, &["run", "--dry-run", "--", "true"], None)
    }
    fn sync_team(&self) -> Value {
        self.secret_json(0, &["sync"], None)["data"]["secrets"].clone()
    }
    fn cache_file(&self) -> PathBuf {
        fs::read_dir(self.home.path().join(".th/secrets"))
            .unwrap()
            .map(|p| p.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "json"))
            .unwrap()
    }
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_secrets() {
    let (origin, state, worker) = start_server();
    let editor = Profile::new("alex", &origin);
    let owner = Profile::new("chen", &origin);
    let viewer = Profile::new("blair", &origin);
    let initial = editor.init_team();
    assert_eq!(initial["status"], "ready", "{initial}");
    assert_eq!(initial["revision"], "0");
    assert_eq!(owner.init_team()["status"], "ready");
    assert_eq!(editor.dry_run(0)["data"]["names"], json!([]));
    let create = editor.set_entry("SERVICE_TOKEN", TOKEN, 0);
    assert_eq!(create["data"]["local_updated"], true);
    assert_eq!(create["data"]["revision"], "1");
    assert_eq!(
        owner.set_entry("SERVICE_TOKEN", "stale", 4)["code"],
        "SECRETS_CONFLICT"
    );
    assert_eq!(owner.sync_team()["revision"], "1");
    state.drop_secret_receipt.store(true, Ordering::Release);
    assert_eq!(
        owner.set_entry("OTHER_TOKEN", "", 0)["data"]["revision"],
        "2"
    );
    assert_eq!(editor.dry_run(0)["data"]["names"], json!(["SERVICE_TOKEN"]));
    assert_eq!(editor.sync_team()["revision"], "2");
    assert_eq!(viewer.init_team()["status"], "viewer");
    let list = viewer.secret_json(0, &["secret", "list"], None);
    assert!(list["data"]["names"].is_null());
    assert!(list["data"]["missing"].is_array());
    for args in [
        ["secret", "list", "--show"],
        ["secret", "get", "SERVICE_TOKEN"],
    ] {
        let denied = viewer.secret_json(3, &args, None);
        assert_eq!(denied["code"], "SECRETS_ACCESS_DENIED");
        assert!(!denied.to_string().contains("SERVICE_TOKEN"));
    }
    viewer.dry_run(3);
    viewer.set_entry("HIDDEN", "x", 3);
    assert_eq!(
        editor.secret_json(0, &["secret", "list"], None)["data"]["names"],
        json!(["OTHER_TOKEN", "SERVICE_TOKEN"])
    );
    let data = fs::read_to_string(editor.cache_file()).unwrap();
    assert!(!data.contains(TOKEN) && !data.contains("SERVICE_TOKEN") && !data.contains(TEST_KEY));
    state.demoted.store(true, Ordering::Release);
    editor.dry_run(0);
    assert_eq!(editor.sync_team()["status"], "viewer");
    editor.dry_run(3);
    assert!(
        !fs::read_to_string(editor.cache_file())
            .unwrap()
            .contains(&data)
    );
    state.demoted.store(false, Ordering::Release);
    assert_eq!(editor.sync_team()["status"], "ready");
    state.removed.store(true, Ordering::Release);
    editor.secret_json(3, &["sync"], None);
    editor.dry_run(3);
    owner.secret_json(0, &["secret", "delete", "SERVICE_TOKEN", "--apply"], None);
    assert_eq!(owner.dry_run(0)["data"]["names"], json!(["OTHER_TOKEN"]));
    stop_server(&origin, &state, worker);
    editor.dry_run(3);
    owner.dry_run(0);
    owner.set_entry("OFFLINE", "x", 5);
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_before_first_adoption() {
    let (origin, state, worker) = start_server();
    let editor = Profile::new("alex", &origin);
    let viewer = Profile::new("blair", &origin);
    for who in [&viewer, &editor] {
        *state.head_failure.lock().unwrap() = Some(HeadFailure::Disconnected);
        let result = who.secret_json(1, &["init", "project", "--team", "demo"], None);
        assert_eq!(result["data"]["secrets"]["revision"], "0");
    }
    let list = || viewer.secret_json(0, &["secret", "list"], None)["data"].clone();
    let report = list();
    assert_eq!(report["status"], "unknown");
    assert_eq!(report["declarations"], json!([]));
    assert_eq!(report.get("missing"), Some(&Value::Null));
    assert!(report.get("names").is_none());
    let ready = viewer.secret_json(0, &["status", "--for", "secret.list"], None);
    assert_eq!(ready["data"]["prerequisites_met"], true);
    viewer.dry_run(3);
    viewer.set_entry("HIDDEN", "x", 3);
    assert_eq!(editor.set_entry("UNCHANGED", "x", 1)["code"], "GIT_FAILED");
    // A similarly named branch must not stand in for the adopted ref.
    let fetch = editor.secret_json(0, &["sync", "--fetch-only"], None);
    assert!(fetch["data"]["adopted"].is_null());
    let branch = editor.root.join(".git/refs/heads/refs/team");
    fs::create_dir_all(&branch).unwrap();
    fs::write(
        branch.join("base"),
        fetch["data"]["downloaded"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(editor.set_entry("UNCHANGED", "x", 1)["code"], "GIT_FAILED");
    assert_eq!(viewer.sync_team()["revision"], "0");
    let adopted = list();
    assert_eq!(adopted["status"], "verified");
    assert_eq!(adopted["missing"], json!([]));

    // A broken ref or unavailable commit must not look like a fresh checkout.
    let reference = viewer.root.join(".git/refs/team/base");
    for broken in ["invalid", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
        fs::write(&reference, broken).unwrap();
        let error = viewer.secret_json(1, &["secret", "list"], None);
        assert_eq!(error["code"], "GIT_FAILED");
    }
    stop_server(&origin, &state, worker);
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_declarations() {
    let (origin, state, worker) = start_server();
    let member = Profile::new("alex", &origin);
    let viewer = Profile::new("blair", &origin);
    member.init_team();
    prepare_draft(&member);
    let path = ".agents/skills/task/secrets.yaml";
    fs::write(
        member.root.join(path),
        "required: [SERVICE_TOKEN, REPORT_KEY]\n",
    )
    .unwrap();
    member.secret_json(
        0,
        &[
            "publish",
            ".agents/skills/task",
            "--apply",
            "-m",
            "Declare inputs",
        ],
        None,
    );
    member.sync_team();
    member.set_entry("SERVICE_TOKEN", TOKEN, 0);
    member.set_entry("UNDECLARED_TOKEN", "unlisted", 0);
    *state.head_failure.lock().unwrap() = Some(HeadFailure::Disconnected);
    viewer.secret_json(1, &["init", "project", "--team", "demo"], None);
    let report = || viewer.secret_json(0, &["secret", "list"], None)["data"].clone();
    viewer.secret_json(0, &["sync", "--fetch-only"], None);
    let pending = report();
    assert_eq!(pending["status"], "unknown");
    assert_eq!(pending["declarations"], json!([]));
    assert_eq!(pending.get("missing"), Some(&Value::Null));
    assert!(!pending.to_string().contains("REPORT_KEY"));
    assert!(!pending.to_string().contains("SERVICE_TOKEN"));
    let output = viewer
        .secret_cli()
        .args(["secret", "list"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Missing declarations unknown"));
    assert!(!text.contains("SERVICE_TOKEN") && !text.contains("REPORT_KEY"));
    viewer.sync_team();
    let items = report();
    assert_eq!(
        items["declarations"],
        json!(["REPORT_KEY", "SERVICE_TOKEN"])
    );
    assert_eq!(items["missing"], json!(["REPORT_KEY"]));
    for who in [&member, &viewer] {
        let diagnostics = who.secret_json(0, &["doctor", "--skill", "task"], None);
        assert_eq!(
            diagnostics["data"]["secret_requirements"]["missing"],
            json!(["REPORT_KEY"])
        );
        assert!(!diagnostics.to_string().contains("UNDECLARED_TOKEN"));
    }
    assert!(!items.to_string().contains("UNDECLARED_TOKEN"));
    fs::write(viewer.root.join(path), "required: [UNDECLARED_TOKEN]\n").unwrap();
    assert_eq!(report(), items);
    fs::write(
        viewer.root.join(path),
        "required: [SERVICE_TOKEN, REPORT_KEY]\n",
    )
    .unwrap();
    fs::write(member.root.join(path), "required: [OTHER_TOKEN]\n").unwrap();
    member.secret_json(
        0,
        &["publish", path, "--apply", "-m", "Change required inputs"],
        None,
    );
    viewer.sync_team();
    let outdated = report();
    assert_eq!(outdated["status"], "unknown");
    assert_eq!(outdated["declarations"], json!(["OTHER_TOKEN"]));
    assert!(outdated["missing"].is_null());
    stop_server(&origin, &state, worker);
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_devices() {
    let (origin, state, worker) = start_server();
    let first = Profile::new("alex", &origin);
    let second = Profile::new("alex", &origin);
    first.init_team();
    first.set_entry("SERVICE_TOKEN", TOKEN, 0);
    let login = ["login", &format!("{origin}/service/")];
    let team = second.secret_json(0, &login, None);
    assert_eq!(team["data"]["secrets"]["revision"], "1", "{team}");
    second.init_team();
    for args in [&["status"][..], &["status", "--for", "run"][..]] {
        let info = second.secret_json(0, args, None);
        assert_eq!(info["data"]["secrets"]["revision"], "1");
        assert!(info["data"]["secrets"]["checked_at"].is_string());
    }
    let path = second.cache_file();
    let initial = fs::read(&path).unwrap();
    let mut bad: Value = serde_json::from_slice(&initial).unwrap();
    bad["snapshot"] = json!("invalid");
    fs::write(&path, bad.to_string()).unwrap();
    for variant in ["invalid", "missing"] {
        if variant == "missing" {
            fs::remove_file(&path).unwrap();
        }
        let attempt = second
            .secret_cli()
            .env("SERVICE_TOKEN", "shell")
            .args(["run", "--", "touch", "forbidden"])
            .output()
            .unwrap();
        assert_eq!(attempt.status.code(), Some(3));
        assert!(!second.root.join("forbidden").exists());
    }
    fs::write(&path, &initial).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    first.set_entry("SERVICE_TOKEN", "updated", 0);
    let locked = second
        .secret_cli()
        .env_remove("TH_TEST_SECRETS_KEY")
        .args(["sync", "--json"])
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&locked.stdout).unwrap();
    assert_eq!(result["data"]["secrets"]["code"], "SECRETS_KEYSTORE_LOCKED");
    assert_eq!(second.dry_run(0)["data"]["revision"], "1");
    assert_eq!(second.sync_team()["revision"], "2");
    second.secret_json(6, &["logout", "--team", "demo"], None);
    second.dry_run(3);
    assert_eq!(second.sync_team()["status"], "signed_out");
    second.secret_json(0, &login, None);
    second.dry_run(0);
    state.demoted.store(true, Ordering::Release);
    second.secret_json(0, &["whoami"], None);
    second.dry_run(3);
    stop_server(&origin, &state, worker);
    first.dry_run(0);
    second.dry_run(3);
}

#[test]
#[ignore = "requires debug CLI and disposable loopback servers"]
fn cli_to_service_team_switch() {
    let (origin, state, worker) = start_server();
    let (other, state_b, worker_b) = start_server();
    let user = Profile::new("alex", &origin);
    user.init_team();
    user.set_entry("SERVICE_TOKEN", TOKEN, 0);
    let path = user.home.path().join(".th/config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut next = config["teams"]["demo"].clone();
    next["connection_id"] = json!("second");
    next["server"] = json!(format!("{other}/service/"));
    next["space"] = json!("secondspace");
    config["teams"]["alternate"] = next;
    fs::write(path, config.to_string()).unwrap();
    let dir = user.home.path().join("other");
    let root = dir.to_str().unwrap();
    user.secret_json(0, &["init", root, "--team", "alternate"], None);
    let b = |args: &[&str], input| {
        user.secret_json(0, &[&["--workspace", root][..], args].concat(), input)
    };
    let dry = ["run", "--dry-run", "--", "true"];
    assert_eq!(b(&dry, None)["data"]["names"], json!([]));
    for name in ["SERVICE_TOKEN", "EXTRA"] {
        b(
            &["secret", "set", name, "--stdin", "--apply"],
            Some("alternate"),
        );
    }
    assert_eq!(
        b(&dry, None)["data"]["names"],
        json!(["EXTRA", "SERVICE_TOKEN"])
    );
    assert_eq!(user.dry_run(0)["data"]["names"], json!(["SERVICE_TOKEN"]));
    let script =
        "test -z \"$EXTRA\" && test -n \"$SERVICE_TOKEN\" && printf %s \"$TH_SECRETS_CONTEXT\"";
    let a = user
        .secret_cli()
        .args(["run", "--", "sh", "-c", script])
        .output()
        .unwrap();
    assert!(a.status.success());
    let nested = user
        .secret_cli()
        .env("TH_SECRETS_CONTEXT", String::from_utf8(a.stdout).unwrap())
        .args(["--workspace", root, "run", "--", "touch", "forbidden"])
        .output()
        .unwrap();
    assert_eq!(nested.status.code(), Some(4));
    assert!(!user.root.join("forbidden").exists() && !dir.join("forbidden").exists());
    user.secret_json(6, &["logout", "--team", "demo"], None);
    user.dry_run(3);
    b(&dry, None);
    stop_server(&origin, &state, worker);
    stop_server(&other, &state_b, worker_b);
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_relogin_with_locked_key_store() {
    let (origin, state, worker) = start_server();
    let member = Profile::new("alex", &origin);
    member.init_team();
    member.set_entry("SERVICE_TOKEN", TOKEN, 0);
    prepare_draft(&member);
    let review = member.secret_json(
        0,
        &[
            "schedule",
            "run",
            "task/check",
            "--with-secrets",
            "--review",
        ],
        None,
    );
    let token = review["data"]["review_id"].as_str().unwrap();
    member.secret_json(6, &["logout", "--team", "demo"], None);
    assert_eq!(member.sync_team()["status"], "signed_out");

    let login = member
        .secret_cli()
        .env_remove("TH_TEST_SECRETS_KEY")
        .args(["login", &format!("{origin}/service/"), "--json"])
        .output()
        .unwrap();
    assert!(login.status.success());
    let result: Value = serde_json::from_slice(&login.stdout).unwrap();
    assert_eq!(result["data"]["verified"], true);
    assert_eq!(result["data"]["secrets"]["code"], "SECRETS_KEYSTORE_LOCKED");
    assert_eq!(member.dry_run(3)["code"], "SECRETS_NOT_READY");
    let status = member.secret_cli().arg("status").output().unwrap();
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("run th sync"));
    let recovered = member.sync_team();
    assert_eq!(recovered["status"], "ready", "{recovered}");
    assert_eq!(member.dry_run(0)["data"]["names"], json!(["SERVICE_TOKEN"]));
    let denied = member.secret_json(4, &["schedule", "run", "--confirm", token], None);
    assert_eq!(denied["code"], "SCHEDULE_REVIEW_REQUIRED");
    assert!(!member.root.join(".git/task-ran").exists());
    stop_server(&origin, &state, worker);
}

fn wait_until(ready: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "fixture did not reach barrier"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_superseded_receipt() {
    let (origin, state, worker) = start_server();
    let editor = Profile::new("alex", &origin);
    editor.init_team();
    state.hold_delivery.store(true, Ordering::Release);
    state.drop_secret_receipt.store(true, Ordering::Release);
    thread::scope(|scope| {
        let writer = scope.spawn(|| editor.set_entry("SERVICE_TOKEN", TOKEN, 5));
        wait_until(|| state.waiting.load(Ordering::Acquire));

        // Before the client learns of the lost reply, another device edits
        // twice and reuses the original request ID at a later revision.
        let request = |change: Option<&Value>| {
            let (status, data) = crate::tests::secrets::call_store(
                &state.tables,
                member("editor"),
                "/v1/secrets",
                change,
            );
            assert_eq!(status, 200);
            data
        };
        let first = request(None);
        let id = first["last_request_id"].as_str().unwrap();
        for (base, operation) in [("1", "another"), ("2", id)] {
            request(Some(&json!({
                "expected_revision":base, "operation_id":operation, "action":"set",
                "name":"SERVICE_TOKEN", "value":"replacement",
            })));
        }
        state.hold_delivery.store(false, Ordering::Release);
        let reply = writer.join().unwrap();
        assert_eq!(reply["code"], "SECRETS_WRITE_UNKNOWN");
        assert_eq!(reply["data"]["operation_id"], id);
    });
    assert_eq!(editor.dry_run(0)["data"]["revision"], "0");
    assert_eq!(editor.sync_team()["revision"], "3");
    stop_server(&origin, &state, worker);
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_inflight_logout() {
    check_inflight_logout(false);
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_inflight_logout_viewer() {
    check_inflight_logout(true);
}

fn check_inflight_logout(viewer: bool) {
    let (origin, state, worker) = start_server();
    let member = Profile::new("alex", &origin);
    member.init_team();
    let alternate = member.home.path().join("second");
    member.secret_json(
        0,
        &["init", alternate.to_str().unwrap(), "--team", "demo"],
        None,
    );
    let cache = member.cache_file();
    state.demoted.store(viewer, Ordering::Release);
    state.hold_delivery.store(true, Ordering::Release);
    let refresh = member
        .secret_cli()
        .args(["sync", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until(|| state.waiting.load(Ordering::Acquire));
    let logout = member
        .secret_cli()
        .current_dir(&alternate)
        .args(["logout", "--team", "demo", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until(|| fs::read_to_string(&cache).unwrap().contains("signed_out"));
    state.hold_delivery.store(false, Ordering::Release);
    let sync = refresh.wait_with_output().unwrap();
    let result: Value = serde_json::from_slice(&sync.stdout).unwrap();
    let expected = if viewer {
        "LOGIN_REQUIRED"
    } else {
        "SECRETS_CHANGED"
    };
    assert_eq!(result["data"]["secrets"]["code"], expected);
    assert_eq!(logout.wait_with_output().unwrap().status.code(), Some(6));
    state.demoted.store(false, Ordering::Release);
    assert_eq!(member.sync_team()["status"], "signed_out");
    assert_eq!(member.dry_run(3)["code"], "LOGIN_REQUIRED");
    member.secret_json(
        3,
        &[
            "--workspace",
            alternate.to_str().unwrap(),
            "run",
            "--dry-run",
            "--",
            "true",
        ],
        None,
    );
    stop_server(&origin, &state, worker);
}

#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_system_precedence() {
    let (origin, state, worker) = start_server();
    let member = Profile::new("alex", &origin);
    member.init_team();
    member.set_entry("SYSTEM_TOKEN", "team", 0);
    member.set_entry("TEAM_ONLY", "shared", 0);
    member.set_entry("EMPTY_TEAM", "", 0);
    for (system, expected) in [(Some("local"), "local"), (Some(""), ""), (None, "team")] {
        let command = || {
            let mut cmd = member.secret_cli();
            cmd.env("PARENT_ONLY", "ordinary")
                .env("EMPTY_TEAM", "preserved");
            if let Some(value) = system {
                cmd.env("SYSTEM_TOKEN", value);
            }
            cmd
        };
        let preview = command()
            .args(["--json", "run", "--dry-run", "--", "true"])
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&preview.stdout).unwrap();
        let expected_names = if system.is_some() {
            json!(["EMPTY_TEAM", "SYSTEM_TOKEN"])
        } else {
            json!(["EMPTY_TEAM"])
        };
        assert_eq!(reply["data"]["collisions"], expected_names);
        let check = r#"test "$SYSTEM_TOKEN" = "$1" && test "$PARENT_ONLY" = ordinary && test "$TEAM_ONLY" = shared && test "$EMPTY_TEAM" = preserved"#;
        for machine in [false, true] {
            let mut cmd = command();
            if machine {
                cmd.arg("--json");
            }
            let result = cmd
                .args(["run", "--", "/bin/sh", "-c", check, "probe", expected])
                .output()
                .unwrap();
            assert!(result.status.success());
        }
    }
    member.secret_json(0, &["secret", "delete", "SYSTEM_TOKEN", "--apply"], None);
    let result = member
        .secret_cli()
        .env("SYSTEM_TOKEN", "local")
        .args([
            "run",
            "--",
            "/bin/sh",
            "-c",
            r#"test "$SYSTEM_TOKEN" = local"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    stop_server(&origin, &state, worker);
}
