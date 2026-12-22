//! Drive the real service router with synthetic Cell identities and a local
//! Git object database behind the GitHub REST interface.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::cell::Cell as Counter;
use std::io::Write;
use std::process::{Command, Stdio};

struct Fixture {
    dir: tempfile::TempDir,
    commits: Counter<usize>,
    trees: Counter<usize>,
    blobs: Counter<usize>,
    lost: Counter<bool>,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
            commits: Counter::new(0),
            trees: Counter::new(0),
            blobs: Counter::new(0),
            lost: Counter::new(false),
        };
        fixture.git(&["init", "-q", "-b", "main"], b"");
        fixture.git(&["commit", "-q", "--allow-empty", "-m", "Initial"], b"");
        fixture
    }
    fn git(&self, args: &[&str], input: &[u8]) -> String {
        String::from_utf8(self.raw_git(args, input))
            .unwrap()
            .trim_end()
            .to_owned()
    }
    fn raw_git(&self, args: &[&str], input: &[u8]) -> Vec<u8> {
        self.git_with_env(args, input, &[])
    }
    fn git_with_env(&self, args: &[&str], input: &[u8], env: &[(&str, &str)]) -> Vec<u8> {
        let mut process = Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Alex")
            .env("GIT_AUTHOR_EMAIL", "alex@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "cli@example.invalid")
            .envs(env.iter().copied())
            .current_dir(self.dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        process.stdin.take().unwrap().write_all(input).unwrap();
        let output = process.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }
    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"], b"")
    }
    fn author(&self, id: &str) -> Value {
        let identity = self.git(&["show", "-s", "--format=%an%x00%ae", id], b"");
        let (name, email) = identity.split_once('\0').unwrap();
        json!({"name":name,"email":email})
    }
    fn blob(&self, data: &[u8]) -> String {
        self.git(&["hash-object", "-w", "--stdin"], data)
    }
    fn write(&self, path: &str, mode: &str, sha: &str) {
        self.git(
            &["update-index", "--add", "--cacheinfo", mode, sha, path],
            b"",
        );
    }
    fn list(&self, query: &str) -> Value {
        let (sha, n) = query.split_once("&per_page=").unwrap();
        let mut rows = vec![];
        for line in self
            .git(&["log", "--format=%H %T %P", &format!("-{n}"), sha], b"")
            .lines()
        {
            let mut words = line.split_whitespace();
            let id = words.next().unwrap();
            let tree = words.next().unwrap();
            let parents = words.map(|x| json!({"sha":x})).collect::<Vec<_>>();
            let message = self.git(&["show", "-s", "--format=%B", id], b"");
            rows.push(json!({"sha":id,"parents":parents,"commit":{
                "tree":{"sha":tree},"message":message,"author":self.author(id)
            }}));
        }
        Value::Array(rows)
    }
    fn make_tree(&self, payload: &Value) -> Value {
        self.trees.set(self.trees.get() + 1);
        self.git(&["read-tree", payload["base_tree"].as_str().unwrap()], b"");
        for change in payload["tree"].as_array().unwrap() {
            let path = change["path"].as_str().unwrap();
            let mode = change["mode"].as_str().unwrap();
            assert_eq!(change["type"], "blob");
            match (change.get("content"), change.get("sha")) {
                (Some(Value::String(text)), None) => {
                    self.write(path, mode, &self.blob(text.as_bytes()));
                }
                (None, Some(Value::String(sha))) => self.write(path, mode, sha),
                (None, Some(Value::Null)) => {
                    self.git(&["update-index", "--force-remove", path], b"");
                }
                _ => panic!("malformed change"),
            }
        }
        json!({"sha":self.git(&["write-tree"],b"")})
    }
    fn make_commit(&self, payload: &Value) -> Value {
        self.commits.set(self.commits.get() + 1);
        assert_eq!(payload["committer"]["name"], "Team Harness");
        assert_eq!(payload["parents"].as_array().unwrap().len(), 1);
        let base = payload["parents"][0].as_str().unwrap();
        let tree = payload["tree"].as_str().unwrap();
        let message = payload["message"].as_str().unwrap();
        let output = self.git_with_env(
            &["commit-tree", tree, "-p", base, "-m", message],
            b"",
            &[
                (
                    "GIT_AUTHOR_NAME",
                    payload["author"]["name"].as_str().unwrap(),
                ),
                (
                    "GIT_AUTHOR_EMAIL",
                    payload["author"]["email"].as_str().unwrap(),
                ),
                (
                    "GIT_COMMITTER_NAME",
                    payload["committer"]["name"].as_str().unwrap(),
                ),
                (
                    "GIT_COMMITTER_EMAIL",
                    payload["committer"]["email"].as_str().unwrap(),
                ),
            ],
        );
        let id = std::str::from_utf8(&output).unwrap().trim_end();
        json!({"sha":id,"tree":{"sha":tree},"parents":[{"sha":base}],"message":message,"author":self.author(id)})
    }
}

impl Transport for &Fixture {
    fn pack(&self, request: OutboundRequest) -> impl Future<Output = Result<Response>> {
        assert_eq!(
            request.url(),
            "https://github.com/example/test.git/git-upload-pack"
        );
        assert_eq!(request.headers().get("git-protocol"), Some("version=2"));
        assert!(request.headers().get("x-cell-session").is_none());
        let mut process = Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .args(["upload-pack", "--stateless-rpc", "."])
            .env("GIT_PROTOCOL", "version=2")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        process
            .stdin
            .take()
            .unwrap()
            .write_all(request.body_bytes())
            .unwrap();
        let output = process.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::future::ready(Ok(Response::bytes(
            200,
            "application/x-git-upload-pack-result",
            output.stdout,
        )))
    }
    fn send(&self, request: OutboundRequest) -> impl Future<Output = Result<OutboundResponse>> {
        let path = request
            .url()
            .strip_prefix("https://api.github.com/repos/example/test/")
            .unwrap();
        assert_eq!(
            request.headers().get("authorization"),
            Some("Bearer synthetic")
        );
        assert_eq!(request.headers().get("x-cell-session"), None);
        let payload: Value = serde_json::from_slice(request.body_bytes()).unwrap_or_default();
        let result = match (request.method(), path) {
            (Method::Get, "git/ref/heads/main") => {
                json!({"ref":"refs/heads/main","object":{"sha":self.head()}})
            }
            (Method::Get, q) if q.starts_with("commits?sha=") => {
                self.list(q.strip_prefix("commits?sha=").unwrap())
            }
            (Method::Get, q) if q.starts_with("git/trees/") => {
                let sha = q
                    .strip_prefix("git/trees/")
                    .unwrap()
                    .strip_suffix("?recursive=1")
                    .unwrap();
                let mut nodes = vec![];
                for line in self.git(&["ls-tree", "-r", sha], b"").lines() {
                    let mut parts = line.split_whitespace();
                    nodes.push(json!({"mode":parts.next(),"type":parts.next(),"sha":parts.next(),"path":parts.next()}));
                }
                json!({"sha":sha,"truncated":false,"tree":nodes})
            }
            (Method::Get, q) if q.starts_with("git/blobs/") => {
                let bytes = self.raw_git(
                    &["cat-file", "blob", q.strip_prefix("git/blobs/").unwrap()],
                    b"",
                );
                json!({"encoding":"base64","content":STANDARD.encode(bytes)})
            }
            (Method::Post, "git/blobs") => {
                self.blobs.set(self.blobs.get() + 1);
                assert_eq!(payload["encoding"], "base64");
                let bytes = STANDARD
                    .decode(payload["content"].as_str().unwrap())
                    .unwrap();
                json!({"sha":self.blob(&bytes)})
            }
            (Method::Post, "git/trees") => self.make_tree(&payload),
            (Method::Post, "git/commits") => self.make_commit(&payload),
            (Method::Patch, "git/refs/heads/main") => {
                assert_eq!(payload["force"], false);
                let sha = payload["sha"].as_str().unwrap();
                self.git(
                    &["update-ref", "refs/heads/main", sha, &format!("{sha}^")],
                    b"",
                );
                if self.lost.replace(false) {
                    return std::future::ready(Err(history::UPSTREAM));
                }
                json!({"object":{"sha":sha}})
            }
            _ => panic!("unexpected GitHub endpoint {path}"),
        };
        std::future::ready(Ok(OutboundResponse::new(
            200,
            Headers::new(),
            result.to_string().into_bytes(),
        )))
    }
}

const SEND: &str = "/v1/publishes";
const LOOKUP: &str = "/v1/publishes/lookup";

fn publication(fixture: &Fixture) -> Value {
    let skill = ".agents/skills/check/SKILL.md";
    let doc = "---\nname: check\ndescription: Test a workflow\n---\n";
    let bin = ".agents/skills/check/test.bin";
    let other = ".agents/skills/check/copy.bin";
    fixture.write(skill, "100644", &fixture.blob(doc.as_bytes()));
    for path in [bin, other] {
        fixture.write(path, "100755", &fixture.blob(b"\0\xff"));
    }
    json!({
        "request_id":"req_01","base":fixture.head(),
        "expected_tree":fixture.git(&["write-tree"],b""),"message":"Test the failure\n\nKeep the useful case.",
        "scope":[skill,bin,other],
        "files":[{"path":skill,"mode":"100644","content":doc},
            {"path":bin,"mode":"100755","base64":"AP8="},{"path":other,"mode":"100755","base64":"AP8="}]
    })
}

fn lookup(batch: &Value) -> Value {
    let mut receipt = batch.clone();
    receipt.as_object_mut().unwrap().remove("scope");
    receipt.as_object_mut().unwrap().remove("files");
    receipt
}

#[test]
fn legacy_receipt_allows_message_lines_reserved_in_new_publications() {
    for (line, account_trailer) in [
        (
            "Team-Account: Example from the old message",
            "Team-Harness-Actor",
        ),
        (
            "Team-Account-ID: Example from the old message",
            "Team-Account",
        ),
    ] {
        let repo = Fixture::new();
        let mut body = publication(&repo);
        body["message"] = json!(format!("Old publication\n\n{line}"));
        if account_trailer == "Team-Account" {
            body["author"] = repo.author("HEAD");
        }
        let message = format!(
            "{}\n\nTeam-Harness-Request: req_01\n{account_trailer}: alex",
            body["message"].as_str().unwrap()
        );
        repo.git(&["commit", "-qm", &message], b"");
        assert_eq!(query(&repo, member("editor"), SEND, Some(&body)).0, 400);
        let (code, receipt) = query(&repo, member("editor"), LOOKUP, Some(&lookup(&body)));
        assert_eq!(code, 200);
        assert_eq!(receipt["commit"], repo.head());
    }
}

#[test]
fn batch_replay_and_lost_reply_preserve_one_official_commit() {
    let repo = Fixture::new();
    let mut body = publication(&repo);
    body["author"] = json!({"name": "Alex Example", "email": "alex.git@example.invalid"});
    body["team_account_name"] = json!("Alex Team");
    let expected = &body["expected_tree"];
    let (code, unknown) = query(&repo, member("editor"), LOOKUP, Some(&lookup(&body)));
    assert_eq!(
        (code, unknown["reason"].as_str()),
        (202, Some("base_current"))
    );
    repo.lost.set(true);
    let (code, receipt) = query(&repo, member("editor"), SEND, Some(&body));
    assert_eq!(code, 201);
    assert_eq!(receipt["commit"], repo.head());
    assert_eq!(receipt["tree"], *expected);
    assert_eq!(repo.author("HEAD"), body["author"]);
    assert_eq!(
        repo.git(&["show", "-s", "--format=%B", "HEAD"], b""),
        format!(
            "{}\n\nTeam-Harness-Request: req_01\nTeam-Account: Alex Team\nTeam-Account-ID: alex",
            body["message"].as_str().unwrap()
        )
    );
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^{tree}"], b""),
        expected.as_str().unwrap()
    );
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^"], b""),
        body["base"].as_str().unwrap()
    );
    assert_eq!(repo.trees.get(), 1);
    assert_eq!(repo.blobs.get(), 1);
    assert_eq!(
        query(&repo, member("editor"), SEND, Some(&body)),
        (200, receipt.clone())
    );
    assert_eq!(
        query(&repo, member("viewer"), LOOKUP, Some(&lookup(&body))),
        (200, receipt)
    );
    let mut altered = body;
    altered["author"]["email"] = json!("different@example.invalid");
    assert_eq!(
        query(&repo, member("viewer"), LOOKUP, Some(&lookup(&altered))).0,
        409
    );
    altered["author"]["email"] = json!("alex.git@example.invalid");
    altered["team_account_name"] = json!("Another display name");
    assert_eq!(
        query(&repo, member("viewer"), LOOKUP, Some(&lookup(&altered))).0,
        409
    );
    altered["team_account_name"] = json!("Alex Team");
    altered["files"][1]["base64"] = json!("AA==");
    assert_eq!(query(&repo, member("editor"), SEND, Some(&altered)).0, 422);
    assert_eq!(repo.commits.get(), 1);
    repo.git(&["fsck", "--strict"], b"");
}

#[test]
fn continuation_is_bound_to_member_request_and_original_head() {
    let repo = Fixture::new();
    let mut body = publication(&repo);
    body["author"] = json!({"name": "Alex Example", "email": "alex.git@example.invalid"});
    body["team_account_name"] = json!("Alex Team");
    let (code, receipt) = query(&repo, member("owner"), SEND, Some(&body));
    assert_eq!(code, 201);
    for _ in 0..16 {
        repo.git(&["commit", "--allow-empty", "-qm", "Follow up"], b"");
    }
    let mut details = lookup(&body);
    let (code, later) = query(&repo, member("editor"), LOOKUP, Some(&details));
    assert_eq!(code, 202);
    assert_eq!(later["reason"], "more_history");
    assert_eq!(later["head"], repo.head());
    details["continuation"] = later["continuation"].clone();
    let mut blair = member("editor");
    blair.set("x-cell-user-id", b"blair".to_vec());
    assert_eq!(query(&repo, blair.clone(), LOOKUP, Some(&details)).0, 400);
    let mut changed = details.clone();
    changed["request_id"] = json!("req_02");
    assert_eq!(query(&repo, member("owner"), LOOKUP, Some(&changed)).0, 400);
    changed = details.clone();
    changed["author"]["name"] = json!("Different Author");
    assert_eq!(query(&repo, member("owner"), LOOKUP, Some(&changed)).0, 400);
    changed = details.clone();
    changed["team_account_name"] = json!("Changed member name");
    assert_eq!(query(&repo, member("owner"), LOOKUP, Some(&changed)).0, 400);
    repo.git(&["commit", "--allow-empty", "-qm", "Another"], b"");
    let head = repo.head();
    assert_eq!(
        query(&repo, member("owner"), LOOKUP, Some(&details)),
        (200, receipt)
    );
    assert_eq!(repo.head(), head);
    let (_, other) = query(&repo, blair.clone(), LOOKUP, Some(&lookup(&body)));
    details["continuation"] = other["continuation"].clone();
    assert_eq!(query(&repo, blair, LOOKUP, Some(&details)).0, 409);
}

#[test]
fn candidate_must_be_complete_and_portable() {
    let repo = Fixture::new();
    let mut body = publication(&repo);
    let original = body.clone();
    body["files"][0]["content"] = json!("---\nname: wrong\ndescription: Wrong\n---\n");
    assert_eq!(query(&repo, member("editor"), SEND, Some(&body)).0, 422);
    body = original.clone();
    body["files"][0]["content"] = json!("---\nname: check\ndescription: Changed\n---\n");
    assert_eq!(query(&repo, member("editor"), SEND, Some(&body)).0, 422);
    body = original.clone();
    body["files"][1]["mode"] = json!("120000");
    assert_eq!(query(Offline, member("editor"), SEND, Some(&body)).0, 422);
    for path in [
        ".local/config",
        "Repositories/org/source",
        "tools/.git/config",
    ] {
        body = original.clone();
        body["scope"][1] = json!(path);
        body["files"][1]["path"] = json!(path);
        assert_eq!(query(Offline, member("editor"), SEND, Some(&body)).0, 403);
    }
    body = original.clone();
    for trailer in ["Team-Harness-Actor", "team-account", " Team-Account-ID "] {
        body["message"] = json!(format!("Example\n{trailer}: someone"));
        assert_eq!(query(Offline, member("editor"), SEND, Some(&body)).0, 400);
    }
    body = original.clone();
    body["author"] = json!({"name": "Alex\nAnother", "email": "alex@example.invalid"});
    assert_eq!(query(Offline, member("editor"), SEND, Some(&body)).0, 400);
    body = original.clone();
    body["team_account_name"] = json!("Name without author");
    assert_eq!(query(Offline, member("editor"), SEND, Some(&body)).0, 400);
    body["author"] = json!({"name": "Alex", "email": "alex@example.invalid"});
    body["team_account_name"] = json!("Alex\nTeam-Account-ID: someone");
    assert_eq!(query(Offline, member("editor"), SEND, Some(&body)).0, 400);
    body = original;
    body["files"][2]["sha"] = json!(null);
    assert_eq!(query(Offline, member("editor"), SEND, Some(&body)).0, 400);
    assert_eq!(repo.commits.get(), 0);
}

mod loopback;

#[test]
fn verified_checkpoint_is_bound_to_its_issuer() {
    let repo = Fixture::new();
    let (code, target) = query(&repo, member("editor"), "/v1/head", None);
    assert_eq!(code, 200);
    repo.git(&["commit", "--allow-empty", "-qm", "Follow up"], b"");
    let query_body = json!({"head":target["head"],"proof":target["proof"]});
    let (code, page) = query(
        &repo,
        member("editor"),
        "/v1/checkpoints",
        Some(&query_body),
    );
    assert_eq!(code, 200);
    assert_eq!(page["head"], target["head"]);
    assert_eq!(page["commits"][0]["sha"], target["head"]);
    assert_eq!(page["commits"][0]["tree"], target["tree"]);
    let mut blair = member("viewer");
    blair.set("x-cell-user-id", b"blair".to_vec());
    assert_eq!(
        query(Offline, blair, "/v1/checkpoints", Some(&query_body)).0,
        400
    );
    let replacement = json!({"head":repo.head(),"proof":target["proof"]});
    assert_eq!(
        query(
            Offline,
            member("editor"),
            "/v1/checkpoints",
            Some(&replacement)
        )
        .0,
        400
    );
}

fn upload(repo: &Fixture, args: &[String]) -> Response {
    use std::fmt::Write as _;
    let mut headers = member("viewer");
    headers.set("git-protocol", b"version=2".to_vec());
    headers.set(
        "content-type",
        b"application/x-git-upload-pack-request".to_vec(),
    );
    let mut body = String::from("0012command=fetch\n0001");
    for arg in args {
        writeln!(body, "{:04x}{arg}", arg.len() + 5).unwrap();
    }
    body.push_str("0009done\n0000");
    let r = Request::new(
        Method::Post,
        "/v1/git/workspace/git-upload-pack",
        None,
        None,
        headers,
        body.into_bytes(),
    );
    block_on(route(r, setting, repo)).unwrap_or_else(error)
}

#[test]
fn git_history_rejects_unpublished_wants_haves_and_other_capabilities() {
    let repo = Fixture::new();
    let want = format!("want {}", repo.head());
    let private = repo.blob(b"pending");
    assert_eq!(upload(&repo, &[format!("want {private}")]).status(), 403);
    for arg in [
        format!("have {private}"),
        format!("want {private}"),
        "include-tag".into(),
        "deepen 1".into(),
    ] {
        assert_eq!(upload(&repo, &[want.clone(), arg]).status(), 403);
    }
    let response = upload(&repo, &[want]);
    assert_eq!(response.status(), 200);
    assert!(response.body().windows(4).any(|part| part == b"PACK"));
}

#[test]
fn mode_changes_and_deletions_must_preserve_valid_packages() {
    let repo = Fixture::new();
    let body = publication(&repo);
    let (status, receipt) = query(&repo, member("owner"), SEND, Some(&body));
    assert_eq!(status, 201);
    assert_eq!(
        repo.author("HEAD"),
        json!({"name":"alex","email":"alex@members.invalid"})
    );
    assert!(
        repo.git(&["show", "-s", "--format=%B", "HEAD"], b"")
            .ends_with("Team-Harness-Actor: alex")
    );
    assert_eq!(
        query(&repo, member("owner"), LOOKUP, Some(&lookup(&body))),
        (200, receipt)
    );
    let skill = ".agents/skills/check/SKILL.md";
    let binary = ".agents/skills/check/test.bin";
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"], b"");
    let mut change = json!({"request_id":"next","message":"Remove a file","base":repo.head(),"expected_tree":body["base"],"scope":[skill],"files":[{"path":skill,"sha":null}]});
    assert_eq!(query(&repo, member("owner"), SEND, Some(&change)).0, 422);
    change["scope"] = json!([binary]);
    change["files"] = json!([{"path":binary,"mode":"100644","sha":repo.blob(b"private")}]);
    assert_eq!(query(&repo, member("owner"), SEND, Some(&change)).0, 403);
    let object = repo.git(&["rev-parse", &format!("HEAD:{binary}")], b"");
    repo.git(&["read-tree", &tree], b"");
    repo.write(binary, "100644", &object);
    change["files"][0]["sha"] = json!(object);
    change["expected_tree"] = json!(repo.git(&["write-tree"], b""));
    assert_eq!(query(&repo, member("owner"), SEND, Some(&change)).0, 201);
    change["base"] = json!(repo.head());
    change["files"] = json!([{"path":binary,"sha":null}]);
    repo.git(&["update-index", "--force-remove", binary], b"");
    change["expected_tree"] = json!(repo.git(&["write-tree"], b""));
    assert_eq!(query(&repo, member("owner"), SEND, Some(&change)).0, 201);
    assert_eq!(repo.commits.get(), 3);
}

#[test]
fn reject_invalid_retained_catalog_before_any_write() {
    let repo = Fixture::new();
    repo.write(
        "repositories.yaml",
        "100644",
        &repo.blob(b"version: 2\nrepositories: []\n"),
    );
    repo.git(&["commit", "-qm", "Invalid catalog"], b"");
    let body = publication(&repo);
    let (status, reply) = query(&repo, member("editor"), SEND, Some(&body));
    assert_eq!(status, 422, "{reply}");
    assert_eq!(reply["name"], "invalid_resource");
    assert_eq!(
        (repo.blobs.get(), repo.trees.get(), repo.commits.get()),
        (0, 0, 0)
    );
}
