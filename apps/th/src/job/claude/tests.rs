//! Use the ordinary CLI parser, request checks, locks and private receipts.
//! No provider, daemon, desktop or login is needed for these fixtures.
use super::*;
use crate::{cli, job, workspace};
use std::{
    env,
    fs::File,
    io::{Seek, Write},
    process::Command,
};
use uuid::Uuid;

const SESSION: &str = "a101fd86-f650-41c5-a7b4-61abf9cca156";
const CORRECTION: &str = "6c92fa22-47a0-44cc-a94c-92d1764d5c14";
const NOTE: &str = "Private corrected rate";

fn input() -> Request {
    Request {
        id: "074112af-0462-4a55-a350-deb1ca811f7e".into(),
        provider: "claude".into(),
        binary: "/fixture/cli".into(),
        profile: "/fixture/profile".into(),
        goal: "Review price".into(),
        material: "Private room quote".into(),
        timeout: 60,
        history: History::Native,
        reader_revision: None,
        remote_control: Some(Options {
            project: "/fixture/project".into(),
            sync: true,
            max_turns: 3,
            wait_for_start: false,
        }),
    }
}

#[test]
fn explicit_sync_is_bound_to_the_provider_history_and_one_bounded_prompt() {
    let original = serde_json::to_value(input()).unwrap();
    for (key, value) in [
        ("/provider", json!("codex")),
        ("/provider", json!("agy")),
        ("/history", json!("temporary")),
        ("/timeout", json!(29)),
        ("/timeout", json!(901)),
        ("/remote_control/sync", json!(false)),
        ("/remote_control/project", json!("relative")),
        ("/remote_control/max_turns", json!(0)),
        ("/remote_control/max_turns", json!(9)),
        ("/goal", json!("/resume")),
        ("/goal", json!("!command")),
        ("/material", json!("a\nb")),
        ("/material", json!("a\\")),
        ("/material", json!("中".repeat(399))),
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(key).unwrap() = value;
        let request: Request = serde_json::from_value(changed).unwrap();
        assert_eq!(
            request.check().unwrap_err().code,
            "INVALID_JOB_INPUT",
            "{key}"
        );
    }
    let mut unknown = original;
    unknown["remote_control"]["enable_always"] = json!(true);
    assert!(serde_json::from_value::<Request>(unknown).is_err());
    let mut request = input();
    request.reader_revision = Some(CORRECTION.into());
    assert!(request.check().is_err());
    request.reader_revision = None;
    request.material = "a".repeat(1200 - request.goal.len() - 1);
    for (timeout, turns) in [(30, 1), (900, 8)] {
        request.timeout = timeout;
        request.remote_control.as_mut().unwrap().max_turns = turns;
        assert_eq!(prompt(&request).len(), 1200);
        request.check().unwrap();
    }
}

#[test]
fn correction_requires_idle_and_is_consumed_once_even_after_a_lost_ack() {
    let command = |text: &str| Some((CORRECTION.into(), text.into()));
    let mut live = Live::new(42, now() + 60);
    live.turn = 1;
    for phase in [
        Phase::Connecting,
        Phase::Sending,
        Phase::Generating,
        Phase::Stopping,
        Phase::Settling,
        Phase::Closed,
    ] {
        live.phase = phase;
        assert!(live.request(1, 3, command(NOTE)).is_err());
    }
    live.phase = Phase::Interrupted;
    live.queued = 1;
    assert!(live.request(1, 3, command(NOTE)).is_err());
    live.queued = 0;
    assert!(live.request(1, 1, command(NOTE)).is_err());
    assert!(live.request(2, 3, command(NOTE)).is_err());
    for text in ["/exit", "!shell", "a\nnext", "other\\", " leading"] {
        assert_eq!(
            live.request(1, 3, command(text)).unwrap_err().code,
            "INVALID_JOB_INPUT"
        );
    }
    assert!(live.corrections.is_empty());
    assert!(live.request(1, 3, command(NOTE)).unwrap());
    assert_eq!(live.phase, Phase::Sending);
    let saved = live.clone();
    assert!(!live.request(1, 3, command(NOTE)).unwrap());
    assert_eq!(
        live.request(1, 3, command("changed")).unwrap_err().code,
        "JOB_CONFLICT"
    );
    assert!(live == saved);
    live.pending = None;
    live.phase = Phase::Answered;
    assert!(
        live.request(1, 3, Some((Uuid::new_v4().to_string(), NOTE.into())))
            .is_err()
    );
    live.turn = 2;
    assert!(!live.request(1, 3, command(NOTE)).unwrap());
    assert_eq!(
        live.request(2, 3, command(NOTE)).unwrap_err().code,
        "JOB_CONFLICT"
    );
    assert!(live.pending.is_none());
    assert_eq!(live.corrections.len(), 1);
}

// Isolate both HOME and stdin. The child runs just this test. Passing a file
// as stdin also exercises the same bounded JSON reader as a piped command.
fn isolated(stdin: &[u8]) -> Option<Workspace> {
    let Ok(path) = env::var("TH_TEST_RC_RECEIPTS") else {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let mut file = tempfile::tempfile_in(&home).unwrap();
        file.write_all(stdin).unwrap();
        file.rewind().unwrap();
        let output = crate::runtime::output(
            Command::new(env::current_exe().unwrap())
                .env_clear()
                .env("HOME", &home)
                .env("TMPDIR", &home)
                .env("TH_TEST_RC_RECEIPTS", &home)
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(&home)
                .stdin(file)
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ]),
            15,
            16384,
        )
        .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    };
    assert_eq!(workspace::home().unwrap(), PathBuf::from(path));
    assert_eq!(env::current_dir().unwrap(), workspace::home().unwrap());
    Some(checkout("review"))
}

fn checkout(name: &str) -> Workspace {
    let args = cli::cli()
        .try_get_matches_from(["th", "init", name])
        .unwrap();
    let w = workspace::init(cli::leaf(&args).1, false).unwrap();
    workspace::by_id(w["local_id"].as_str().unwrap()).unwrap()
}

fn invoke(w: &Workspace, args: &[&str]) -> Result<Value> {
    let parsed = cli::cli()
        .try_get_matches_from(["th", "job"].into_iter().chain(args.iter().copied()))
        .unwrap();
    let (op, m) = cli::leaf(&parsed);
    job::run(&op, m, w)
}

fn reviewed(w: &Workspace) -> Job {
    let mut j = Job::new(w, input()).unwrap();
    j.authority = Some(
        serde_json::from_value(json!({
            "account_key":digest(b"account"),"binding":digest(b"binding"),
            "executable":digest(b"executable"),"subscription":digest(b"plan")
        }))
        .unwrap(),
    );
    j.review_id = j.review_token().unwrap();
    j.save().unwrap();
    j
}

fn active(w: &Workspace, phase: Phase) -> (Job, File) {
    let mut j = reviewed(w);
    let _lock = store::lock().unwrap();
    j.queue_confirmed().unwrap();
    let lease = store::claim(&j.input.id).unwrap();
    let mut live = Live::new(42, now() + 60);
    live.phase = phase;
    live.turn = 1;
    live.remote_digest = Some(digest(b"native locator"));
    j.session = Some(SESSION.into());
    j.live = Some(live);
    j.change(State::Running, None).unwrap();
    (j, lease)
}

#[test]
fn review_is_frozen_and_a_cancelled_token_cannot_start_work() {
    let Some(w) = isolated(&serde_json::to_vec(&input()).unwrap()) else {
        return;
    };
    let draft = Job::new(&w, input()).unwrap();
    let preview = draft.preview(true);
    assert_eq!(preview["state"], "preview");
    assert_eq!(preview["plan"]["turns"], 3);
    assert_eq!(preview["plan"]["input"]["remote_control"]["sync"], true);
    assert!(
        preview.get("confirm_command").is_none() && preview["plan"]["provider_check"].is_null()
    );
    let mut j = reviewed(&w);
    let token = j.review_id.clone();
    assert_eq!(j.preview(false)["review_id"], token);
    if cfg!(target_os = "macos") {
        // The stub path has no executable. Re-reviewing the same input can
        // only succeed by finding the previously saved, unexpired review.
        assert_eq!(
            invoke(&w, &["submit", "--review"]).unwrap(),
            j.preview(false)
        );
    }
    assert!(store::existing(&j, None).unwrap().is_some());
    let mut changed = serde_json::to_value(&j.input).unwrap();
    changed["remote_control"]["max_turns"] = json!(4);
    let altered = Job::new(&w, serde_json::from_value(changed).unwrap()).unwrap();
    assert!(matches!(store::existing(&altered,None),Err(e) if e.code=="JOB_CONFLICT"));
    j.input = altered.input;
    j.input_digest = j.input.hash().unwrap();
    assert_eq!(j.validate().unwrap_err().code, "JOB_CONFLICT");
    assert_eq!(
        invoke(&w, &["cancel", &j.input.id]).unwrap()["state"],
        "cancelled"
    );
    assert_eq!(
        invoke(&w, &["submit", "--confirm", &token]).unwrap()["state"],
        "cancelled"
    );
    assert!(store::claim(&j.input.id).is_err());
}

#[test]
fn no_fallback_from_claude_without_explicit_remote_control() {
    let mut request = input();
    request.remote_control = None;
    let Some(w) = isolated(&serde_json::to_vec(&request).unwrap()) else {
        return;
    };
    assert_eq!(
        invoke(&w, &["submit", "--dry-run"]).unwrap_err().code,
        "JOB_ROUTE_UNAVAILABLE"
    );
    assert!(store::list(&w).unwrap().is_empty());
    let routes = job::routes();
    let claude = routes["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["provider"] == "claude")
        .unwrap();
    assert_eq!(claude["desktop"]["automatic_fallback"], false);
    assert_eq!(claude["capabilities"]["live_takeover"], false);
    assert_eq!(claude["capabilities"]["steer"], false);
}

#[test]
fn a_duplicate_field_cannot_redirect_a_correction() {
    let Some(w) = isolated(br#"{"text":"original","text":"redirected"}"#) else {
        return;
    };
    let (j, _lease) = active(&w, Phase::Answered);
    let args = [
        "correct",
        &j.input.id,
        "--turn",
        "1",
        "--request-id",
        CORRECTION,
    ];
    assert_eq!(invoke(&w, &args).unwrap_err().code, "INVALID_JOB_INPUT");
    let stored = store::get(&j.input.id, None).unwrap().unwrap();
    assert_eq!(stored.receipt_digest, j.receipt_digest);
}

#[test]
fn stop_targets_exactly_one_turn_while_cancel_ends_the_session() {
    let Some(w) = isolated(b"") else { return };
    let (j, _lease) = active(&w, Phase::Generating);
    let id = &j.input.id;
    let stop = |turn| invoke(&w, &["stop", id, "--turn", turn]);
    assert_eq!(stop("2").unwrap_err().code, "JOB_CONTROL_UNAVAILABLE");
    let requested = stop("1").unwrap();
    assert_eq!(requested["state"], "running");
    let details = &requested["remote_control"];
    assert_eq!(details["phase"], "stopping");
    assert_eq!(details["stop_requested_for"], 1);
    assert_eq!(details["interrupted"], json!([]));
    assert_eq!(stop("1").unwrap(), requested);
    let cancel = invoke(&w, &["cancel", id]).unwrap();
    assert_eq!(cancel["state"], "cancelling");
    assert_eq!(invoke(&w, &["cancel", id]).unwrap(), cancel);
    let opened = invoke(&w, &["open", id]).unwrap();
    assert!(opened["native"].get("remote_digest").is_none());
    assert_eq!(
        invoke(&w, &["open", id, "--verify"]).unwrap_err().code,
        "JOB_CONTROL_UNAVAILABLE"
    );
}

#[test]
fn correction_uses_private_stdin_and_does_not_disclose_it_in_status() {
    let Some(w) = isolated(&serde_json::to_vec(&json!({"text":NOTE})).unwrap()) else {
        return;
    };
    let (j, _lease) = active(&w, Phase::Answered);
    let id = &j.input.id;
    let accepted = invoke(
        &w,
        &["correct", id, "--turn", "1", "--request-id", CORRECTION],
    )
    .unwrap();
    assert_eq!(accepted["remote_control"]["correction_pending"], true);
    let stored = store::get(id, None).unwrap().unwrap();
    assert_eq!(stored.live.as_ref().unwrap().pending.as_deref(), Some(NOTE));
    for v in [
        accepted,
        invoke(&w, &["status", id]).unwrap(),
        invoke(&w, &["list"]).unwrap(),
        invoke(&w, &["result", id]).unwrap(),
    ] {
        let wire = v.to_string();
        for private in [
            NOTE,
            CORRECTION,
            SESSION,
            &j.review_id,
            &j.input.material,
            &digest(b"account"),
            &digest(b"native locator"),
        ] {
            assert!(!wire.contains(private));
        }
    }
    let opened = invoke(&w, &["open", id]).unwrap();
    assert_eq!(opened["native"]["title"], title(SESSION));
    assert_eq!(opened["native"]["remote_digest"], digest(b"native locator"));
    for key in ["opened", "control_transferred", "verified"] {
        assert_eq!(opened["native"][key], false);
    }
    assert_eq!(opened["remote_control"]["viewer_verified"], false);
    assert!(!opened.to_string().contains(SESSION));
    for op in [
        "job.status",
        "job.result",
        "job.open",
        "job.stop",
        "job.correct",
    ] {
        assert_eq!(
            job::peer_read(op, id, &w, CORRECTION).unwrap_err().code,
            "JOB_NOT_FOUND"
        );
    }
}

#[test]
fn expired_or_abandoned_workers_reject_new_controls_and_hide_the_locator() {
    let Some(w) = isolated(b"") else { return };
    let other = checkout("other");
    let (mut j, lease) = active(&w, Phase::Generating);
    let id = j.input.id.clone();
    let stop = ["stop", &id, "--turn", "1"];
    assert_eq!(invoke(&other, &stop).unwrap_err().code, "JOB_NOT_FOUND");
    j.live.as_mut().unwrap().deadline = now() - 1;
    j.save().unwrap();
    assert_eq!(
        invoke(&w, &stop).unwrap_err().code,
        "JOB_CONTROL_UNAVAILABLE"
    );
    assert!(
        invoke(&w, &["open", &id]).unwrap()["native"]
            .get("title")
            .is_none()
    );
    j.live.as_mut().unwrap().deadline = now() + 60;
    j.save().unwrap();
    drop(lease);
    let view = invoke(&w, &["open", &id]).unwrap();
    assert_eq!(view["state"], "uncertain");
    assert_eq!(view["reason"], "JOB_OWNER_LOST");
    assert!(view["native"].get("remote_digest").is_none());
    assert_eq!(
        invoke(&w, &stop).unwrap_err().code,
        "JOB_CONTROL_UNAVAILABLE"
    );
    assert_eq!(
        invoke(&w, &["submit", "--confirm", &j.review_id]).unwrap()["state"],
        "uncertain"
    );
}

#[test]
fn completed_job_only_discloses_the_answer_via_result_and_never_opens_desktop() {
    let Some(w) = isolated(b"") else { return };
    let (mut j, lease) = active(&w, Phase::Answered);
    let id = j.input.id.clone();
    let live = j.live.as_mut().unwrap();
    live.phase = Phase::Closed;
    live.turn = 3;
    live.answer_digest = Some(digest(b"Private answer"));
    j.result = Some("Private answer".into());
    j.output_digest = live.answer_digest.clone();
    j.change(State::Completed, None).unwrap();
    drop(lease);
    for op in ["status", "open", "cancel"] {
        let view = invoke(&w, &[op, &id]).unwrap();
        assert_eq!(view["state"], "completed");
        assert!(!view.to_string().contains("Private answer"));
        assert!(view["native"].get("title").is_none());
        assert!(view["native"].get("link").is_none());
    }
    assert_eq!(
        invoke(&w, &["result", &id]).unwrap()["result"],
        "Private answer"
    );
    assert_eq!(
        invoke(&w, &["open", &id, "--verify"]).unwrap_err().code,
        "JOB_CONTROL_UNAVAILABLE"
    );
}

#[test]
fn waiting_for_a_viewer_needs_one_explicit_start_and_never_a_second_input() {
    let Some(w) = isolated(&[]) else { return };
    let mut job = reviewed(&w);
    let original = job.input_digest.clone();
    job.input.remote_control.as_mut().unwrap().wait_for_start = true;
    job.input_digest = job.input.hash().unwrap();
    assert_ne!(original, job.input_digest);
    job.review_id = job.review_token().unwrap();
    job.queue_confirmed().unwrap();
    let _lease = store::claim(&job.input.id).unwrap();
    let mut live = Live::new(42, now() + 60);
    assert!(live.start().is_err());
    live.remote_digest = Some(digest(b"one trusted bridge"));
    live.phase = Phase::Ready;
    job.session = Some(SESSION.into());
    job.live = Some(live);
    job.change(State::Running, None).unwrap();
    let id = &job.input.id;
    assert_eq!(
        invoke(&w, &["status", id]).unwrap()["remote_control"]["phase"],
        "ready"
    );
    assert_eq!(
        invoke(&w, &["start", id]).unwrap()["remote_control"]["start_requested"],
        true
    );
    let first = store::get(id, None).unwrap().unwrap().receipt_digest;
    invoke(&w, &["start", id]).unwrap();
    assert_eq!(store::get(id, None).unwrap().unwrap().receipt_digest, first);
    let cancel = invoke(&w, &["cancel", id]).unwrap();
    assert_eq!(
        invoke(&w, &["start", id]).unwrap()["state"],
        cancel["state"]
    );
}

#[test]
fn an_unrelated_broken_receipt_cannot_block_an_exact_review() {
    let Some(w) = isolated(b"") else { return };
    let j = reviewed(&w);
    let root = workspace::home().unwrap().join(".th/jobs");
    let other = root.join(format!("{}.json", Uuid::new_v4()));
    // Match the private receipt mode even when the caller uses umask 022.
    workspace::write(&other, b"{").unwrap();
    crate::review::check(&other, false).unwrap();
    let id = &j.input.id;
    invoke(&w, &["cancel", id]).unwrap();
    // The list must not claim completeness. Only an exact, independently
    // validated target can still be inspected by its confirmation token.
    assert!(store::list(&w).is_err());
    let confirm = || invoke(&w, &["submit", "--confirm", &j.review_id]);
    assert_eq!(confirm().unwrap()["state"], "cancelled");
    std::fs::write(root.join(format!("{id}.json")), b"{").unwrap();
    assert!(confirm().is_err());
    assert_eq!(std::fs::read(other).unwrap(), b"{");
}
