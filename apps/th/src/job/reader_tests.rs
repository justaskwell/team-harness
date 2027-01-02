//! Exercise the actual private receipt path without touching the user's HOME.
use super::*;
use crate::workspace;
use std::{env, process::Command};
use uuid::Uuid;

fn isolated() -> Option<Workspace> {
    let Ok(home) = env::var("TH_TEST_JOB_READER_HOME") else {
        let dir = tempfile::tempdir().unwrap();
        let name = std::thread::current().name().unwrap().to_owned();
        let out = Command::new(env::current_exe().unwrap())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", dir.path())
            .env("TMPDIR", dir.path())
            .env("TH_TEST_JOB_READER_HOME", dir.path())
            .current_dir(dir.path())
            .args(["--exact", &name])
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return None;
    };
    assert_eq!(workspace::home().unwrap(), PathBuf::from(home));
    let args = cli::cli()
        .try_get_matches_from(["th", "init", "project"])
        .unwrap();
    let created = workspace::init(cli::leaf(&args).1, false).unwrap();
    Some(workspace::by_id(created["local_id"].as_str().unwrap()).unwrap())
}

fn reviewed(w: &Workspace, revision: &str) -> Job {
    let input = Request {
        id: Uuid::new_v4().to_string(),
        provider: "codex".into(),
        binary: "/fixture/bin".into(),
        profile: "/fixture/profile".into(),
        goal: "review".into(),
        material: "sample".into(),
        timeout: 30,
        history: History::Temporary,
        reader_revision: Some(revision.into()),
        remote_control: None,
    };
    let mut job = Job::new(w, input).unwrap();
    job.authority = Some(
        serde_json::from_value(json!({
            "account":"test","executable":"binary","runtime":"test","config":"config",
            "subscription":"test","model":"test"
        }))
        .unwrap(),
    );
    job.review_id = job.review_token().unwrap();
    job.save().unwrap();
    job
}

#[test]
fn proposed_or_withdrawn_reader_never_receives_job_metadata() {
    let Some(w) = isolated() else { return };
    let rev = Uuid::new_v4().to_string();
    let id = reviewed(&w, &rev).input.id;
    let path = workspace::home()
        .unwrap()
        .join(".th/jobs")
        .join(format!("{id}.json"));
    let proposal = std::fs::read(&path).unwrap();
    let mut disclosed = Vec::new();
    for state in ["reviewed", "cancelled"] {
        let action = if state == "reviewed" {
            "status"
        } else {
            "cancel"
        };
        let args = cli::cli()
            .try_get_matches_from(["th", "job", action, &id])
            .unwrap();
        let (op, m) = cli::leaf(&args);
        assert_eq!(run(&op, m, &w).unwrap()["state"], state);
        for operation in ["job.status", "job.result"] {
            match peer_read(operation, &id, &w, &rev) {
                Err(e) => assert_eq!(e.code, "JOB_NOT_FOUND"),
                Ok(_) => disclosed.push((state, operation)),
            }
        }
    }
    assert_eq!(disclosed, [] as [(&str, &str); 0]);
    // An orphaned claim can make a restored proposal appear uncertain.
    // That observed state must not manufacture evidence of confirmation.
    workspace::write(&path, &proposal).unwrap();
    assert_eq!(
        store::get(&id, None).unwrap().unwrap().state,
        State::Uncertain
    );
    assert_eq!(
        peer_read("job.status", &id, &w, &rev).unwrap_err().code,
        "JOB_NOT_FOUND"
    );
}

#[test]
fn confirmed_reader_is_bound_to_the_receipt_and_original_expiry() {
    let Some(mut w) = isolated() else { return };
    let rev = Uuid::new_v4().to_string();
    let mut job = reviewed(&w, &rev);
    let id = job.input.id.clone();
    let original_deadline = job.expires_at;
    job.queue_confirmed().unwrap();
    assert_eq!(
        peer_read("job.status", &id, &w, &rev).unwrap()["state"],
        "queued"
    );
    let claim = store::claim(&id).unwrap();
    job.change(State::Running, None).unwrap();
    let running = peer_read("job.result", &id, &w, &rev).unwrap();
    assert_eq!(running["state"], "running");
    assert!(running.get("result").is_none());
    job.result = Some("answer".into());
    job.output_digest = Some(digest(b"answer"));
    job.change(State::Completed, None).unwrap();
    drop(claim);
    let status = peer_read("job.status", &id, &w, &rev).unwrap();
    assert_eq!(status["expires_at"], original_deadline);
    assert!(status.get("result").is_none());
    assert_eq!(
        peer_read("job.result", &id, &w, &rev).unwrap()["result"],
        "answer"
    );
    for op in ["job.open", "job.list", "job.cancel", "job.submit"] {
        assert_eq!(
            peer_read(op, &id, &w, &rev).unwrap_err().code,
            "JOB_NOT_FOUND"
        );
    }
    assert_eq!(
        peer_read("job.result", &id, &w, &Uuid::new_v4().to_string())
            .unwrap_err()
            .code,
        "JOB_NOT_FOUND"
    );
    let original = w.binding.local_id.clone();
    w.binding.local_id = Uuid::new_v4().to_string();
    assert_eq!(
        peer_read("job.status", &id, &w, &rev).unwrap_err().code,
        "JOB_NOT_FOUND"
    );
    w.binding.local_id = original;
    for state in [State::Blocked, State::Cancelled, State::Uncertain] {
        let mut terminal = reviewed(&w, &rev);
        terminal.queue_confirmed().unwrap();
        terminal.change(state, None).unwrap();
        let view = peer_read("job.status", &terminal.input.id, &w, &rev).unwrap();
        assert_eq!(view["state"], json!(state));
        assert!(view.get("result").is_none());
    }
    // Construct an already expired fixture without waiting for the clock.
    let mut expired = reviewed(&w, &rev);
    expired.expires_at = now() - 1;
    expired.review_id = expired.review_token().unwrap();
    expired.queue_confirmed().unwrap();
    assert_eq!(
        peer_read("job.status", &expired.input.id, &w, &rev)
            .unwrap_err()
            .code,
        "JOB_NOT_FOUND"
    );
}
