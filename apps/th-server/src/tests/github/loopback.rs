//! Local-only transport fixture. Run with a debug CLI and disposable homes.
//! The real service verifies identities and emits requests to the Git adapter.
use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

mod agents;
mod schedule;
mod secrets;
mod terminal;

#[derive(Default)]
struct State {
    tables: crate::tests::secrets::Memory,
    mailbox: agents::Mailbox,
    drop_secret_receipt: AtomicBool,
    hold_delivery: AtomicBool,
    waiting: AtomicBool,
    demoted: AtomicBool,
    removed: AtomicBool,
    revoked: AtomicBool,
    renamed: AtomicBool,
    drop_receipt: AtomicBool,
    stop: AtomicBool,
    checkpoints: AtomicUsize,
    cut_pack: AtomicBool,
    lookups: AtomicUsize,
    head_failure: std::sync::Mutex<Option<HeadFailure>>,
}

enum HeadFailure {
    Expired,
    Removed,
    Disconnected,
}

fn read_headers(reader: &mut impl BufRead, path: &str, state: &State) -> Option<Headers> {
    let mut headers = Headers::new();
    for line in reader.by_ref().lines().take(128) {
        let line = line.unwrap();
        if line.is_empty() {
            break;
        }
        let (k, v) = line.split_once(':').unwrap();
        if !k.to_ascii_lowercase().starts_with("x-cell-")
            || matches!(
                k.to_ascii_lowercase().as_str(),
                "x-cell-workspace" | "x-cell-session"
            )
        {
            headers.set(k, v.trim().as_bytes().to_vec());
        }
    }
    headers.set("x-cell-space", b"demo".to_vec());
    if path == "/service/v1/head" {
        match state.head_failure.lock().unwrap().take() {
            Some(HeadFailure::Expired) => headers.set("x-cell-session", b"expired".to_vec()),
            Some(HeadFailure::Removed) => state.removed.store(true, Ordering::Release),
            Some(HeadFailure::Disconnected) => return None,
            None => {}
        }
    }
    Some(headers)
}

fn identity(headers: &Headers, state: &State) -> Option<(&'static str, &'static str)> {
    match headers.get("x-cell-session") {
        Some("binding.alex") if state.removed.load(Ordering::Acquire) => Some(("alex", "")),
        Some("binding.alex") => {
            let role = if state.demoted.load(Ordering::Acquire) {
                "viewer"
            } else {
                "editor"
            };
            Some(("alex", role))
        }
        Some("binding.chen") => Some(("chen", "owner")),
        Some("binding.blair") if !state.revoked.load(Ordering::Acquire) => {
            Some(("blair", "viewer"))
        }
        _ => None,
    }
}

fn authenticate(headers: &mut Headers, state: &State) {
    if let Some((user, role)) = identity(headers, state)
        && headers.get("x-cell-workspace") == Some("team")
    {
        for (k, v) in member(role).iter_utf8() {
            if !role.is_empty() || !k.starts_with("x-cell-workspace-") {
                headers.set(k, v.as_bytes().to_vec());
            }
        }
        headers.set("x-cell-user-id", user.as_bytes().to_vec());
    }
}

fn respond(repo: &Fixture, conn: TcpStream, state: &State) {
    conn.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    conn.set_write_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut reader = BufReader::new(&conn);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut fields = line.split_whitespace();
    let method = match fields.next() {
        Some("POST") => Method::Post,
        Some("GET") => Method::Get,
        _ => return,
    };
    let path = fields.next().unwrap();
    let Some(mut headers) = read_headers(&mut reader, path, state) else {
        return;
    };
    let n = headers
        .get("content-length")
        .unwrap_or("0")
        .parse()
        .unwrap();
    assert!(n <= 4 * 1024 * 1024);
    let mut body = vec![0; n];
    reader.read_exact(&mut body).unwrap();
    let account = identity(&headers, state);
    let response = if let Some(resource) = path.strip_prefix("/applications/demo/auth/") {
        mock_auth(resource, account, state, &body)
    } else {
        authenticate(&mut headers, state);
        let route_path = path.strip_prefix("/service").unwrap();
        let request = Request::new(method.clone(), route_path, None, None, headers, body);
        if route_path == "/v1/mailbox" {
            let Some(response) = state.mailbox.serve(request) else {
                return;
            };
            response
        } else {
            block_on(route_with_store(request, setting, repo, &state.tables)).unwrap_or_else(error)
        }
    };
    eprintln!("{} {}", path, response.status());
    if path == "/service/v1/secrets" && state.hold_delivery.load(Ordering::Acquire) {
        state.waiting.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while state.hold_delivery.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }
    if path == "/service/v1/secrets"
        && method == Method::Post
        && response.status() == 200
        && state.drop_secret_receipt.swap(false, Ordering::AcqRel)
    {
        return;
    }
    if path == "/service/v1/checkpoints" && response.status() == 200 {
        state.checkpoints.fetch_add(1, Ordering::Relaxed);
    }
    if path == "/service/v1/publishes/lookup" {
        state.lookups.fetch_add(1, Ordering::Relaxed);
    }
    if path == "/service/v1/publishes"
        && response.status() == 201
        && state.drop_receipt.swap(false, Ordering::AcqRel)
    {
        // Lose the receipt and advance the official branch beyond both page sizes.
        for n in 0..66 {
            repo.git(
                &["commit", "--allow-empty", "-qm", &format!("Next {n}")],
                b"",
            );
        }
        return;
    }
    transmit(conn, &response, state);
}

fn transmit(mut conn: TcpStream, response: &Response, state: &State) {
    let media = response
        .headers()
        .get("content-type")
        .unwrap_or("application/json");
    let retry = response
        .headers()
        .get("retry-after")
        .map_or_else(String::new, |s| format!("Retry-After: {s}\r\n"));
    write!(conn,"HTTP/1.1 {} Result\r\n{retry}Content-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status(),response.body().len()).unwrap();
    if response.body().windows(4).any(|part| part == b"PACK")
        && state.cut_pack.swap(false, Ordering::AcqRel)
    {
        conn.write_all(&response.body()[..response.body().len() / 2])
            .unwrap();
    } else {
        conn.write_all(response.body()).unwrap();
    }
}

fn mock_auth(
    resource: &str,
    account: Option<(&str, &str)>,
    state: &State,
    body: &[u8],
) -> Response {
    let renamed = state.renamed.load(Ordering::Acquire);
    let data = match (resource, account) {
        ("applications", _) => {
            json!({"binding_id":"binding","items":[{"entry":"web","provider":"google","id":"app"}]})
        }
        ("account", Some((who, _))) => {
            let name = match (who, renamed) {
                ("alex", false) => "Alex Team",
                ("alex", true) => "Alex Renamed",
                _ => "Blair Team",
            };
            json!({"account":{"id":who,"display_name":name},"session":{"application_id":"app","account_id":who}})
        }
        ("workspace", Some((_, role))) if !role.is_empty() => {
            let query: Value = serde_json::from_slice(body).unwrap();
            if query["action"] == "members" {
                let mut rows =
                    vec![json!({"account_id":"chen","role":"owner","workspace_id":"team"})];
                if !state.removed.load(Ordering::Acquire) {
                    rows.push(json!({"account_id":"alex","role":"editor","workspace_id":"team"}));
                }
                if !state.revoked.load(Ordering::Acquire) {
                    rows.push(json!({"account_id":"blair","role":"viewer","workspace_id":"team"}));
                }
                for row in &mut rows {
                    row["joined_at"] = json!("2026-01-01T00:00:00Z");
                }
                json!({"page_index":0,"page_size":100,"total_pages":1,"total_items":rows.len(),"items":rows})
            } else {
                json!({"status":"active","role":role,"workspace_id":"team","version":1})
            }
        }
        _ => return error(DENIED),
    };
    Response::json(200, &data)
}

struct Profile {
    cli: PathBuf,
    home: tempfile::TempDir,
    root: PathBuf,
    origin: String,
    user: String,
}

impl Profile {
    fn new(user: &str, origin: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".th");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            home.path().join(".gitconfig"),
            format!("[user]\n\tname = {user} Local\n\temail = {user}.git@example.invalid\n"),
        )
        .unwrap();
        let cfg = json!({"teams":{"demo":{
            "connection_id":"connection","workspace_id":"team","application_id":"app","space":"demo",
            "account_id":user,"server":format!("{origin}/service/"),"role":match user {"alex" => "editor", "chen" => "owner", _ => "viewer"},"binding_id":"binding"
        }}});
        fs::write(dir.join("config.json"), cfg.to_string()).unwrap();
        let cli = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("th");
        let root = home.path().join("project");
        Self {
            cli,
            home,
            root,
            origin: origin.into(),
            user: user.into(),
        }
    }

    fn run(&self, expected: i32, args: &[&str]) -> Value {
        let output = Command::new(&self.cli)
            .args(args)
            .arg("--json")
            .env_clear()
            .env("HOME", self.home.path())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TH_AUTO_UPDATE", "0")
            .env("TH_TEST_MANAGER", "/usr/bin/false")
            .env("TH_TEST_CELL_API", &self.origin)
            .env("TH_TEST_SESSION", format!("binding.{}", self.user))
            .env("NO_PROXY", "127.0.0.1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(if self.root.exists() {
                self.root.as_path()
            } else {
                self.home.path()
            })
            .stdin(Stdio::null())
            .output()
            .expect("cargo build -p th before this test");
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(expected), "{args:?} {reply}");
        reply["data"].clone()
    }
}

// Exercise both real adapters against identical invalid inputs. No valid
// publication is sent here. The successful flow below verifies acceptance.
fn reject_invalid_resources(alex: &Profile) {
    let fixture = Fixture::new();
    for (path, content, message) in [
        (
            "repositories.yaml",
            "version: 1\nrepositories:\n- id: 1\n  name: org/-bad\n  description: Test\n  url: https://github.com/org/-bad.git\n",
            "Test",
        ),
        (
            "repositories.yaml",
            "version: 1\nrepositories:\n- id: 1\n  name: org/bad.git\n  description: Test\n  url: https://github.com/org/bad.git.git\n",
            "Test",
        ),
        (
            ".agents/skills/task/SKILL.md",
            "---\nname: other\ndescription: Test\n---\n",
            "Test",
        ),
        ("README.md", "Test", "Test\n\n  team-Harness-Extra: no"),
    ] {
        let file = alex.root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, content).unwrap();
        alex.run(2, &["publish", path, "--review", "-m", message]);
        fs::remove_file(file).unwrap();

        fixture.git(&["read-tree", "HEAD"], b"");
        fixture.write(path, "100644", &fixture.blob(content.as_bytes()));
        let request = json!({"base":fixture.head(),"request_id":"bad","scope":[path],
            "expected_tree":fixture.git(&["write-tree"],b""),"message":message,
            "files":[{"path":path,"mode":"100644","content":content}]});
        let (status, reply) = query(&fixture, member("editor"), SEND, Some(&request));
        assert!(matches!(status, 400 | 422), "{status}: {reply}");
    }
    assert_eq!(fixture.trees.get(), 0);
    assert_eq!(fixture.commits.get(), 0);
}

fn prepare_draft(alex: &Profile) {
    fs::write(alex.root.join("AGENTS.md"), "Unpublished draft\n").unwrap();
    let directory = alex.root.join(".agents/skills/task");
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("SKILL.md"),
        "---\nname: task\ndescription: A test\n---\n",
    )
    .unwrap();
    fs::write(directory.join("fixture.bin"), [0, 1, 255]).unwrap();
    fs::write(
        directory.join("schedules.yaml"),
        r#"version: 1
schedules:
  - name: check
    description: Write a local test marker.
    cron: "0 9 * * 1-5"
    run: ["sh", "check.sh"]
"#,
    )
    .unwrap();
    fs::write(
        directory.join("check.sh"),
        r#"touch "$TH_WORKSPACE_ROOT/.git/task-ran""#,
    )
    .unwrap();
}

fn share_documents(alex: &Profile, blair: &Profile) {
    let name = "docs/gateway/guide.md";
    let guide = alex.root.join(name);
    fs::create_dir_all(guide.parent().unwrap()).unwrap();
    fs::write(&guide, "First edition").unwrap();
    fs::write(alex.root.join("docs/draft.md"), "Separate draft").unwrap();
    assert_eq!(alex.run(0, &["diff", "docs/gateway"])["total_items"], 1);
    let all = alex.run(0, &["publish", "--all", "--dry-run"]);
    assert!(all["paths"].as_array().unwrap().contains(&json!(name)));
    let plan = alex.run(0, &["publish", "docs/gateway/", "--dry-run"]);
    assert_eq!(plan["paths"], json!([name]));
    alex.run(0, &["publish", "docs/gateway", "--apply"]);
    blair.run(0, &["sync"]);
    assert_eq!(
        fs::read_to_string(blair.root.join(name)).unwrap(),
        "First edition"
    );
    assert!(!blair.root.join("docs/draft.md").exists());
    fs::write(&guide, "Second edition").unwrap();
    alex.run(0, &["publish", name, "--apply"]);
    blair.run(0, &["sync"]);
    assert_eq!(
        fs::read_to_string(blair.root.join(name)).unwrap(),
        "Second edition"
    );
    fs::remove_file(guide).unwrap();
    alex.run(0, &["publish", name, "--apply"]);
    blair.run(0, &["sync"]);
    assert!(!blair.root.join(name).exists());
}

fn share_custom_paths(alex: &Profile, blair: &Profile) {
    let path = "tools/checks/verify.sh";
    let script = alex.root.join(path);
    let content = "#!/bin/sh\ntouch .git/workspace-script-ran\n";
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(&script, content).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        alex.root.join("Makefile"),
        "check:\n\ttools/checks/verify.sh\n",
    )
    .unwrap();
    fs::write(alex.root.join("tools/draft.sh"), "# Separate draft\n").unwrap();
    fs::create_dir_all(alex.root.join("scripts")).unwrap();
    fs::write(alex.root.join("scripts/local.py"), "# Local only\n").unwrap();
    assert_eq!(alex.run(0, &["status"])["total_items"], 0);
    assert_eq!(alex.run(0, &["diff", "tools/checks"])["total_items"], 1);
    assert_eq!(
        alex.run(0, &["publish", "--all", "--dry-run"])["changed"],
        false
    );
    let plan = alex.run(
        0,
        &["publish", "tools/checks", path, "Makefile", "--dry-run"],
    );
    assert_eq!(plan["paths"], json!(["Makefile", path]));
    alex.run(0, &["publish", "tools/checks", "Makefile", "--apply"]);

    let makefile = blair.root.join("Makefile");
    fs::write(&makefile, "Personal").unwrap();
    let fetched = blair.run(0, &["sync", "--fetch-only"]);
    let incoming = blair.run(0, &["diff", "--incoming", "Makefile"]);
    assert_eq!(incoming["items"][0]["local_overlap"], true);
    assert_eq!(
        blair.run(0, &["sync", "--dry-run"])["local_overlap"],
        json!(["Makefile"])
    );
    blair.run(4, &["sync"]);
    assert_eq!(fs::read_to_string(&makefile).unwrap(), "Personal");
    fs::remove_file(&makefile).unwrap();
    blair.run(4, &["sync", "--to", fetched["target"].as_str().unwrap()]);
    let nested = blair.root.join("tools/.git");
    fs::create_dir_all(&nested).unwrap();
    blair.run(4, &["sync"]);
    assert!(!blair.root.join(path).exists());
    fs::remove_dir(nested).unwrap();
    blair.run(0, &["sync"]);
    assert!(makefile.is_file());
    let received = blair.root.join(path);
    assert_eq!(fs::read_to_string(&received).unwrap(), content);
    assert_ne!(
        fs::metadata(&received).unwrap().permissions().mode() & 0o111,
        0
    );
    assert!(!blair.root.join("tools/draft.sh").exists());

    fs::write(&script, "# Edited\n").unwrap();
    fs::remove_file(alex.root.join("Makefile")).unwrap();
    fs::write(alex.root.join("tools/checks/new.sh"), "# Local only\n").unwrap();
    let all = alex.run(0, &["publish", "--all", "--dry-run"]);
    assert_eq!(all["paths"], json!(["Makefile", path]));
    alex.run(0, &["publish", "--all", "--apply"]);
    blair.run(0, &["sync"]);
    assert_eq!(fs::read_to_string(&received).unwrap(), "# Edited\n");
    assert!(!makefile.exists());
    assert!(!blair.root.join("tools/checks/new.sh").exists());
    fs::write(alex.root.join("Makefile"), "Recreated").unwrap();
    assert_eq!(
        alex.run(0, &["publish", "--all", "--dry-run"])["changed"],
        false
    );
    for who in [alex, blair] {
        assert!(!who.root.join(".git/workspace-script-ran").exists());
    }
}

fn check_publication_author(colleague: &Profile, commit: &str) {
    let attribution = Command::new("git")
        .current_dir(&colleague.root)
        .args([
            "show",
            "-s",
            "--format=%an%n%ae%n%(trailers:key=Team-Account,valueonly)%(trailers:key=Team-Account-ID,valueonly)",
            commit,
        ])
        .output()
        .unwrap();
    assert!(attribution.status.success());
    assert_eq!(
        std::str::from_utf8(&attribution.stdout).unwrap().trim(),
        "alex Local\nalex.git@example.invalid\nAlex Team\nalex"
    );
}

fn start_server() -> (String, Arc<State>, thread::JoinHandle<usize>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let state = Arc::new(State::default());
    let server = state.clone();
    let worker = thread::spawn(move || {
        let repo = Fixture::new();
        for conn in listener.incoming() {
            if server.stop.load(Ordering::Acquire) {
                break;
            }
            respond(&repo, conn.unwrap(), &server);
        }
        repo.git(&["fsck", "--strict"], b"");
        repo.commits.get()
    });
    (origin, state, worker)
}

fn stop_server(origin: &str, state: &State, worker: thread::JoinHandle<usize>) -> usize {
    state.stop.store(true, Ordering::Release);
    drop(TcpStream::connect(origin.strip_prefix("http://").unwrap()).unwrap());
    worker.join().unwrap()
}

// A later Git authorization check can invalidate a successful Secrets refresh.
#[test]
#[ignore = "requires debug CLI and disposable loopback server"]
fn cli_to_service_secrets_after_head_failure() {
    use HeadFailure::*;
    for (failure, exit, status, code) in [
        (Disconnected, 1, "ready", None),
        (Removed, 3, "denied", Some("SECRETS_ACCESS_DENIED")),
        (Expired, 3, "signed_out", Some("LOGIN_REQUIRED")),
    ] {
        let (origin, state, worker) = start_server();
        let member = Profile::new("alex", &origin);
        member.secret_json(0, &["init", "project", "--team", "demo"], None);
        member.secret_json(
            0,
            &["secret", "set", "SERVICE_TOKEN", "--stdin", "--apply"],
            Some("local-test"),
        );
        if matches!(failure, Removed) {
            *state.head_failure.lock().unwrap() = Some(Removed);
            let output = member.secret_cli().arg("sync").output().unwrap();
            assert_eq!(output.status.code(), Some(3));
            let message = String::from_utf8(output.stderr).unwrap();
            assert!(message.contains("SECRETS_ACCESS_DENIED") && !message.contains("ready"));
            state.removed.store(false, Ordering::Release);
        }
        *state.head_failure.lock().unwrap() = Some(failure);
        let result = member.secret_json(exit, &["sync"], None);
        let report = &result["data"]["secrets"];
        stop_server(&origin, &state, worker);

        let run = member.secret_json(
            if code.is_some() { 3 } else { 0 },
            &[
                "run",
                "--",
                "sh",
                "-c",
                r#"test -n "$SERVICE_TOKEN" && touch ran"#,
            ],
            None,
        );
        assert_eq!(member.root.join("ran").exists(), code.is_none());
        assert_eq!(run["code"], json!(code));
        assert_eq!(report["status"], status, "{result}");
        assert_eq!(report["code"], run["code"]);
    }
}

#[test]
#[ignore = "requires the debug th binary and loopback access"]
fn cli_to_service() {
    let (origin, state, worker) = start_server();
    let alex = Profile::new("alex", &origin);
    let blair = Profile::new("blair", &origin);
    for who in [&alex, &blair] {
        who.run(0, &["init", "project", "--team", "demo"]);
        let account = who.run(0, &["whoami"]);
        assert_eq!(account["account_id"], who.user);
    }
    reject_invalid_resources(&alex);
    share_custom_paths(&alex, &blair);
    prepare_draft(&alex);
    let preview = alex.run(
        0,
        &[
            "publish",
            ".agents/skills/task",
            "--review",
            "-m",
            "Fixture",
        ],
    );
    let confirm = [
        "publish",
        "--confirm",
        preview["review_id"].as_str().unwrap(),
    ];
    fs::write(
        alex.home.path().join(".gitconfig"),
        "[user]\n\tname = Updated Local\n\temail = updated.git@example.invalid\n",
    )
    .unwrap();
    state.drop_receipt.store(true, Ordering::Release);
    let pending = alex.run(5, &confirm);
    state.renamed.store(true, Ordering::Release);
    let result = alex.run(
        0,
        &[
            "status",
            "--request",
            pending["request_id"].as_str().unwrap(),
        ],
    );
    assert_eq!(result["status"], "confirmed");
    alex.run(0, &["sync"]);
    assert_eq!(result["tree"], preview["expected_tree"]);
    assert_eq!(alex.run(4, &confirm)["commit"], result["commit"]);
    assert_eq!(
        fs::read_to_string(alex.root.join("AGENTS.md")).unwrap(),
        "Unpublished draft\n"
    );
    assert_eq!(state.lookups.load(Ordering::Acquire), 5);
    state.cut_pack.store(true, Ordering::Release);
    blair.run(0, &["sync"]);
    assert!(!state.cut_pack.load(Ordering::Acquire));
    assert!(state.checkpoints.load(Ordering::Acquire) >= 2);
    check_publication_author(&blair, result["commit"].as_str().unwrap());
    assert_eq!(
        fs::read(blair.root.join(".agents/skills/task/fixture.bin")).unwrap(),
        [0, 1, 255]
    );
    assert!(!blair.root.join("AGENTS.md").exists());
    for who in [&alex, &blair] {
        let list = who.run(0, &["schedule", "list", "--source", "skill"]);
        let task = &list["items"][0];
        assert_eq!(task["task"], "task/check");
        assert_eq!(task["approval"], "none");
        assert_eq!(task["enabled"], false);
        assert_eq!(task["dispatch"], "disabled");
        assert_eq!(task["blockers"], json!([]));
        assert!(!who.home.path().join(".th/schedules").exists());
        assert!(!who.root.join(".git/task-ran").exists());
    }
    share_documents(&alex, &blair);
    state.revoked.store(true, Ordering::Release);
    blair.run(3, &["sync"]);
    assert!(blair.root.join(".agents/skills/task/SKILL.md").exists());
    assert_eq!(stop_server(&origin, &state, worker), 6);
}
