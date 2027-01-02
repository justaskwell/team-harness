//! No daemon, signed client, profile, device or provider calls.
use super::*;
use crate::job::claude::{Correction, events::Turn};
use std::{
    fs,
    io::{Seek, Write},
    os::unix::fs::symlink,
};

fn private_file(path: &Path, bytes: &[u8]) -> File {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    f.write_all(bytes).unwrap();
    f
}

#[test]
fn history_needs_a_complete_line_and_preserves_even_an_unfinished_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().canonicalize().unwrap().join("history.jsonl");
    let mut history = HistoryFile::default();
    assert!(!history.read(&file).unwrap());
    let mut writer = private_file(&file, b"{}\n");
    assert!(history.read(&file).unwrap());
    writer.write_all(b"{").unwrap();
    assert!(!history.read(&file).unwrap());
    assert_eq!(history.bytes, b"{}\n{");
    writer.write_all(b"}\n").unwrap();
    assert!(history.read(&file).unwrap());
    assert_eq!(history.bytes, b"{}\n{}\n");
    writer.rewind().unwrap();
    writer.write_all(b"[]\n").unwrap();
    assert!(history.read(&file).is_err());
    assert_eq!(history.bytes, b"{}\n{}\n");
}

#[test]
fn an_identical_replacement_link_or_missing_file_loses_the_original_binding() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let file = dir.join("history.jsonl");
    let original = dir.join("original");
    let link = dir.join("link");
    private_file(&file, b"{}\n");
    let mut history = HistoryFile::default();
    assert!(history.read(&file).unwrap());
    fs::rename(&file, &original).unwrap();
    assert!(history.read(&file).is_err());
    private_file(&file, b"{}\n");
    assert!(history.read(&file).is_err());
    symlink(&file, &link).unwrap();
    assert!(HistoryFile::default().read(&link).is_err());
    fs::hard_link(&file, dir.join("alias")).unwrap();
    assert!(HistoryFile::default().read(&file).is_err());
    assert!(HistoryFile::default().read(&dir).is_err());
}

#[test]
fn history_cannot_follow_a_redirected_parent_even_to_the_same_file() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let child = dir.join("project");
    let moved = dir.join("moved");
    fs::create_dir(&child).unwrap();
    let path = child.join("history.jsonl");
    private_file(&path, b"{}\n");
    let mut history = HistoryFile::default();
    assert!(history.read(&path).unwrap());
    fs::rename(&child, &moved).unwrap();
    symlink(&moved, &child).unwrap();
    assert!(history.read(&path).is_err());
    assert!(HistoryFile::default().read(&path).is_err());
}

#[test]
fn an_oversized_append_never_replaces_the_last_verified_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap().join("history.jsonl");
    let file = private_file(&path, b"{}\n");
    let mut history = HistoryFile::default();
    assert!(history.read(&path).unwrap());
    file.set_len(8 * 1024 * 1024 + 1).unwrap();
    assert!(history.read(&path).is_err());
    assert_eq!(history.bytes, b"{}\n");
}

fn input(origin: &str, text: &str) -> Turn {
    Turn {
        prompt: text.to_string(),
        origin: origin.to_string(),
        answer: None,
        interrupted: false,
        usage: None,
    }
}

fn snapshot(turns: Vec<Turn>) -> Snapshot {
    Snapshot {
        remote_digest: digest(b"test"),
        turns,
        queued: 0,
    }
}

#[test]
fn only_exact_typed_input_confirms_a_worker_submission() {
    let sent = [(1, digest(b"first")), (3, digest(b"edit"))];
    let mut s = snapshot(vec![
        input("typed", "first"),
        input("queued", "native"),
        input("typed", "edit"),
    ]);
    validate_turns(&s, &sent, 3).unwrap();
    // A queued message can occupy a native turn but cannot acknowledge
    // the worker's Return, even with the same text in the same position.
    for (index, origin, text) in [
        (0, "typed", "first "),
        (0, "queued", "first"),
        (1, "typed", "native"),
        (1, "unknown", "native"),
        (2, "typed", "other"),
        (2, "queued", "edit"),
    ] {
        let original = std::mem::replace(&mut s.turns[index], input(origin, text));
        let error = validate_turns(&s, &sent, 3).unwrap_err();
        assert_eq!(error.code, "JOB_INPUT_UNCONFIRMED");
        s.turns[index] = original;
    }
    assert!(validate_turns(&s, &sent[..1], 3).is_err());
    assert!(validate_turns(&snapshot(vec![input("queued", "first")]), &[], 3).is_err());
}

#[test]
fn pending_native_inputs_count_against_the_same_turn_limit() {
    let sent = [(1, digest(b"first"))];
    let mut s = snapshot(vec![input("typed", "first")]);
    let mut live = Live::new(123, now() + 60);
    s.queued = 1;
    validate_turns(&s, &sent, 2).unwrap();
    observe(&mut live, &s, false);
    assert_eq!(live.queued, 1);
    assert!(live.request(1, 2, None).is_err());
    s.queued = 2;
    assert_eq!(
        validate_turns(&s, &sent, 2).unwrap_err().code,
        "JOB_TURN_LIMIT"
    );
    s.turns[0].answer = Some("first result".into());
    s.turns.push(input("queued", "next"));
    s.queued = 0;
    validate_turns(&s, &sent, 2).unwrap();
    assert_eq!(
        validate_turns(&s, &sent, 1).unwrap_err().code,
        "JOB_TURN_LIMIT"
    );
}

fn corrected() -> (Live, Snapshot) {
    let mut s = snapshot(vec![
        input("typed", "first"),
        input("queued", "native"),
        input("typed", "edit"),
    ]);
    s.turns[0].answer = Some("initial".into());
    s.turns[1].interrupted = true;
    s.turns[2].answer = Some("revised".into());
    let mut live = Live::new(123, now() + 60);
    live.remote_digest = Some(s.remote_digest.clone());
    live.corrections.push(Correction {
        id: uuid::Uuid::new_v4().to_string(),
        turn: 2,
        hash: digest(b"edit"),
    });
    observe(&mut live, &s, true);
    (live, s)
}

#[test]
fn reopening_requires_the_exact_approved_first_input_and_every_worker_correction() {
    let (live, s) = corrected();
    verify_snapshot(&live, &s, "first", 3).unwrap();
    assert!(verify_snapshot(&live, &s, "other", 3).is_err());
    assert!(verify_snapshot(&live, &s, "first", 2).is_err());
    for (index, origin, text) in [
        (0, "typed", "first "),
        (0, "queued", "first"),
        (1, "typed", "native"),
        (2, "typed", "edit "),
        (2, "queued", "edit"),
    ] {
        let (_, mut changed) = corrected();
        changed.turns[index].origin = origin.into();
        changed.turns[index].prompt = text.into();
        assert!(
            verify_snapshot(&live, &changed, "first", 3).is_err(),
            "turn {}",
            index + 1
        );
    }
}

#[test]
fn equal_turn_counts_cannot_hide_a_different_binding_interruption_or_answer() {
    let (live, mut s) = corrected();
    verify_snapshot(&live, &s, "first", 4).unwrap();
    for key in [
        "binding",
        "turn",
        "queue",
        "origin",
        "interruptions",
        "digest",
    ] {
        let mut changed = live.clone();
        match key {
            "binding" => changed.remote_digest = Some(digest(b"other")),
            "turn" => changed.turn = 2,
            "queue" => changed.queued = 1,
            "origin" => changed.origin = Some("queued".into()),
            "interruptions" => changed.interrupted = vec![1],
            "digest" => changed.answer_digest = None,
            _ => unreachable!(),
        }
        assert!(verify_snapshot(&changed, &s, "first", 4).is_err(), "{key}");
    }
    s.turns[2].answer = Some("different".into());
    assert!(verify_snapshot(&live, &s, "first", 4).is_err());
}

#[test]
fn a_stop_request_needs_native_confirmation_and_cannot_follow_the_next_turn() {
    let mut live = Live::new(123, now() + 60);
    let mut s = snapshot(vec![input("typed", "first")]);
    observe(&mut live, &s, false);
    assert_eq!(live.phase, Phase::Generating);
    live.request(1, 3, None).unwrap();
    observe(&mut live, &s, true);
    assert_eq!(live.phase, Phase::Stopping);
    assert_eq!(live.interrupted, [] as [usize; 0]);
    s.turns[0].interrupted = true;
    observe(&mut live, &s, false);
    assert_eq!(live.phase, Phase::Settling);
    observe(&mut live, &s, true);
    assert_eq!(live.phase, Phase::Interrupted);
    assert!(live.answer_digest.is_none());
    s.turns.push(input("queued", "new turn"));
    observe(&mut live, &s, false);
    assert_eq!(live.phase, Phase::Generating);
    assert_eq!(live.turn, 2);
    assert_eq!(live.interrupted, [1]);
    assert_eq!(live.origin.as_deref(), Some("queued"));
    s.turns[1].answer = Some("final".into());
    observe(&mut live, &s, true);
    assert_eq!(live.phase, Phase::Answered);
    assert_eq!(live.answer_digest, Some(digest(b"final")));
    s.turns.push(input("typed", "last"));
    observe(&mut live, &s, false);
    assert!(live.answer_digest.is_none());
    assert_eq!(live.interrupted, [1]);
}

#[test]
fn a_reply_that_wins_a_stop_race_is_neither_a_stop_nor_immediately_editable() {
    let mut live = Live::new(123, now() + 60);
    let mut s = snapshot(vec![input("typed", "first")]);
    observe(&mut live, &s, false);
    live.request(1, 2, None).unwrap();
    s.turns[0].answer = Some("finished".into());
    observe(&mut live, &s, false);
    assert_eq!(live.phase, Phase::Settling);
    assert_eq!(live.interrupted, [] as [usize; 0]);
    let correction = (uuid::Uuid::new_v4().to_string(), "edit".into());
    assert!(live.request(1, 2, Some(correction.clone())).is_err());
    assert!(live.pending.is_none());
    observe(&mut live, &s, true);
    assert_eq!(live.phase, Phase::Answered);
    assert!(live.request(1, 2, Some(correction)).unwrap());
    assert_eq!(live.pending.as_deref(), Some("edit"));
}

// Build only the in-memory receipt. None of these synthetic paths are opened.
fn running() -> Job {
    let id = uuid::Uuid::new_v4().to_string();
    serde_json::from_value(json!({
        "input":{
            "request_id":id,"provider":"claude","binary":"/test/cli",
            "profile":"/test/profile","goal":"check","material":"total",
            "timeout":60,"history":"native",
            "remote_control":{"project":"/test/project","sync":true,"max_turns":3}
        },
        "root":"/test","local_id":id,"review_nonce":id,"review_id":id,
        "receipt_digest":"","input_digest":"","observed_at":now(),
        "state":"running","expires_at":now()+600,"session":id,
        "live":Live::new(123,now()+60)
    }))
    .unwrap()
}

#[test]
fn cancellation_expiry_and_the_monotonic_deadline_each_block_input() {
    let stop = AtomicBool::new(false);
    let original = running();
    let mut current: Job =
        serde_json::from_value(serde_json::to_value(&original).unwrap()).unwrap();
    let mut run = Run {
        job: &original,
        id: original.session.clone().unwrap(),
        path: PathBuf::new(),
        stop: &stop,
        end: Instant::now() + Duration::from_secs(60),
        history: HistoryFile::default(),
        sent: vec![],
        interrupted: None,
    };
    run.allowed(&current).unwrap();
    stop.store(true, Ordering::Release);
    assert_eq!(run.allowed(&current).unwrap_err().code, "JOB_INTERRUPTED");
    stop.store(false, Ordering::Release);
    current.state = State::Cancelling;
    assert_eq!(run.allowed(&current).unwrap_err().code, "JOB_INTERRUPTED");
    current.state = State::Running;
    current.expires_at = now();
    assert_eq!(run.allowed(&current).unwrap_err().code, "JOB_TIMEOUT");
    current.expires_at = now() + 600;
    current.live.as_mut().unwrap().deadline = now();
    assert_eq!(run.allowed(&current).unwrap_err().code, "JOB_TIMEOUT");
    current.live.as_mut().unwrap().deadline = now() + 60;
    run.allowed(&current).unwrap();
    run.end = Instant::now();
    assert_eq!(run.allowed(&current).unwrap_err().code, "JOB_TIMEOUT");
}

#[test]
fn viewing_a_connected_session_does_not_submit_the_prompt() {
    let mut req = running().input;
    let mut live = Live::new(42, now() + 60);
    live.remote_digest = Some(digest(b"confirmed bridge"));
    assert_eq!(
        next_input(&mut live, &req, true, 0, false).unwrap(),
        Some(prompt(&req))
    );
    req.remote_control.as_mut().unwrap().wait_for_start = true;
    for _ in 0..3 {
        assert_eq!(next_input(&mut live, &req, true, 0, false).unwrap(), None);
        assert_eq!(live.phase, Phase::Ready);
    }
    live.start().unwrap();
    assert_eq!(next_input(&mut live, &req, false, 0, false).unwrap(), None);
    assert_eq!(
        next_input(&mut live, &req, true, 0, false).unwrap(),
        Some(prompt(&req))
    );
    assert_eq!(next_input(&mut live, &req, true, 0, true).unwrap(), None);
    live.turn = 1;
    assert_eq!(next_input(&mut live, &req, true, 1, false).unwrap(), None);
}
