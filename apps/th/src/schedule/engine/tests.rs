use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, Instant},
};

fn execute(root: &Path, task: &Task, plan: &Value) -> Result<Value> {
    let copy = stage(root, task, plan)?;
    process::run(root, task, plan, copy.path(), "test-run", None, None)
}

const SAMPLE: &str = r#"version: 1
schedules:
  - name: check
    description: Count local changes
    cron: "0 9 * * 1-5"
    run: [sh, "scripts/check now.sh", "--json", "two words"]
"#;

fn skill(root: &Path, name: &str, recipe: &str) {
    let package = root.join(SKILLS).join(name);
    fs::create_dir_all(package.join("scripts")).unwrap();
    fs::write(
        package.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Verify\n---\n"),
    )
    .unwrap();
    fs::write(package.join(RECIPE), recipe).unwrap();
    fs::write(
        package.join("scripts/check now.sh"),
        r#"set -eu
test "$1" = --json
test "$2" = 'two words'
test "$TH_AUTO_UPDATE" = 0
test -z "${CARGO_MANIFEST_DIR-}"
test "$PWD" != "$TH_WORKSPACE_ROOT"
! read -r unused
test -f SKILL.md
cat scripts/result.json
echo 'private-output' >&2
echo 'ran' > "$TH_WORKSPACE_ROOT/ran"
"#,
    )
    .unwrap();
    fs::write(package.join("scripts/result.json"), r#"{"findings": 2}"#).unwrap();
}

fn personal(args: &[&str]) -> Task {
    Task {
        name: "local".into(),
        description: "Check".into(),
        cron: "0 0 * * *".into(),
        timeout: 10,
        run: args.iter().map(ToString::to_string).collect(),
    }
}

#[test]
fn discovery_compartmentalizes_malformed_definitions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    skill(root, "valid", SAMPLE);
    for (name, part, replacement) in [
        ("bad-key", "run:", "typo:"),
        ("bad-version", "version: 1", "version: 2"),
        ("duplicate", "version: 1", "version: 1\nversion: 1"),
        ("bad-command", "[sh,", "[true,"),
        ("bad-cron", "0 9 * * 1-5", "never"),
        ("bad-secret", "--json", "--token=private-output"),
        ("bad-time", "run:", "timeout: 0\n    run:"),
    ] {
        skill(root, name, &SAMPLE.replace(part, replacement));
    }
    let (items, warnings) = discover(root).unwrap();
    assert_eq!(items.len(), 1, "{warnings:?}");
    assert_eq!(items[0].name, "valid/check");
    assert_eq!(items[0].timeout, 300);
    assert_eq!(warnings.len(), 7);
    assert!(!format!("{warnings:?}").contains("private-output"));
    assert!(!root.join("ran").exists());
}

#[test]
fn package_snapshot_binds_helpers_and_modes_and_keeps_streams_private() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    skill(root, "verify", SAMPLE);
    let task = discover(root).unwrap().0.remove(0);
    let plan = inspect(root, &task).unwrap();
    assert_eq!(plan["files"].as_object().unwrap().len(), 4);
    assert!(!root.join("ran").exists());
    let helper = root.join(SKILLS).join("verify/scripts/result.json");
    fs::write(&helper, r#"{"findings": 0}"#).unwrap();
    assert_eq!(execute(root, &task, &plan).unwrap_err().exit, 4);
    assert!(!root.join("ran").exists());
    let edited = inspect(root, &task).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(execute(root, &task, &edited).unwrap_err().exit, 4);
    fs::write(&helper, r#"{"findings": 2}"#).unwrap();
    let result = execute(root, &task, &inspect(root, &task).unwrap()).unwrap();
    assert_eq!(result["outcome"], "findings", "{result}");
    assert_eq!(result["findings"], 2);
    assert_eq!(result["exit_code"], 0);
    assert!(result["duration_ms"].is_u64());
    assert!(!result.to_string().contains("private-output"));
    assert!(root.join("ran").exists());
}

#[test]
fn source_edits_between_staging_and_launch_cannot_change_executed_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    skill(root, "race", SAMPLE);
    let task = discover(root).unwrap().0.remove(0);
    let reviewed = inspect(root, &task).unwrap();
    let copy = tempfile::tempdir().unwrap();
    let staged = inputs::plan(root, &task, Some(copy.path())).unwrap();
    assert_eq!(staged, reviewed);
    let scripts = root.join(SKILLS).join("race/scripts");
    fs::write(scripts.join("check now.sh"), "exit 5\n").unwrap();
    fs::write(scripts.join("result.json"), r#"{"findings": 9}"#).unwrap();
    let result = process::run(root, &task, &staged, copy.path(), "test-run", None, None).unwrap();
    assert_eq!(result["findings"], 2, "{result}");
    assert_eq!(execute(root, &task, &reviewed).unwrap_err().exit, 4);
}

#[test]
fn direct_skill_script_checks_and_uses_its_interpreter() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let recipe = SAMPLE.replace("[sh, \"scripts/", "[\"./scripts/");
    skill(root, "direct", &recipe);
    let task = discover(root).unwrap().0.remove(0);
    let script = root.join(SKILLS).join("direct/scripts/check now.sh");
    let source = fs::read_to_string(&script).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        inspect(root, &task).unwrap_err().code,
        "SCHEDULE_SCRIPT_REQUIRED"
    );
    fs::write(&script, "#!/missing/interpreter\n").unwrap();
    assert_eq!(
        inspect(root, &task).unwrap_err().code,
        "SCHEDULE_PROGRAM_UNAVAILABLE"
    );
    fs::write(&script, format!("#!/usr/bin/env sh\n{source}")).unwrap();
    let plan = inspect(root, &task).unwrap();
    assert!(plan["interpreter"].is_string());
    let result = execute(root, &task, &plan).unwrap();
    assert_eq!(result["outcome"], "findings", "{result}");
    assert_eq!(result["findings"], 2);
}

#[test]
fn entry_path_changes_and_bad_dependencies_fail_before_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    symlink("/", root.join("link")).unwrap();
    for args in [
        &["/bin/sh", "../check.sh"][..],
        &["/bin/sh", "link/bin/sh"],
        &["/bin/sh", "missing.sh"],
        &["./link/bin/sh"],
        &["./missing"],
        &["definitely-not-a-program-th-check"],
    ] {
        assert!(inspect(root, &personal(args)).is_err(), "{args:?}");
    }
    skill(root, "package", SAMPLE);
    let task = discover(root).unwrap().0.remove(0);
    symlink("/", root.join(SKILLS).join("package/linked")).unwrap();
    assert!(inspect(root, &task).is_err());
    symlink(
        root.join(SKILLS).join("package"),
        root.join(SKILLS).join("outside"),
    )
    .unwrap();
    assert_eq!(discover(root).unwrap().1.len(), 1);
}

#[test]
fn personal_script_relative_entry_survives_move() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("one");
    fs::create_dir(&root).unwrap();
    let script = root.join("task.sh");
    fs::write(&script, b"#!/bin/sh\nprintf 'private-output'\n: > ran\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let task = personal(&["./task.sh"]);
    let plan = inspect(&root, &task).unwrap();
    let new_root = tmp.path().join("two");
    fs::rename(root, &new_root).unwrap();
    let result = execute(&new_root, &task, &plan).unwrap();
    assert_eq!(result["outcome"], "success", "{result}");
    assert!(!result.to_string().contains("private-output"));
    assert!(new_root.join("ran").exists());
    fs::write(new_root.join("task.sh"), "#!/bin/sh\n: > wrong\n").unwrap();
    assert_eq!(execute(&new_root, &task, &plan).unwrap_err().exit, 4);
    assert!(!new_root.join("wrong").exists());
}

#[test]
fn preserve_exit_and_bound_output() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("entry.sh"),
        "dd if=/dev/zero bs=1024 count=150\nprintf private-output\nexit 7\n",
    )
    .unwrap();
    let task = personal(&["sh", "entry.sh"]);
    let result = execute(root, &task, &inspect(root, &task).unwrap()).unwrap();
    assert_eq!(result["outcome"], "failed");
    assert_eq!(result["exit_code"], 7);
    assert!(!result.to_string().contains("private-output"));
}

#[test]
fn secrets_run_retains_only_the_count_from_a_report() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("entry.sh"),
        r#"test "$TH_SECRETS_CONTEXT" = synthetic || exit 1
printf '{"findings":2,"summary":"private-output","coverage":"incomplete","verification_required":true}'"#,
    )
    .unwrap();
    let task = personal(&["sh", "entry.sh"]);
    let plan = inspect(root, &task).unwrap();
    let copy = stage(root, &task, &plan).unwrap();
    let table = crate::secrets::Table {
        entries: th_secrets::Entries::new(),
        revision: "1".into(),
        team: "test".into(),
        binding: "synthetic".into(),
        checked_at: "2026-01-01T00:00:00Z".into(),
    };
    let result = process::run(
        root,
        &task,
        &plan,
        copy.path(),
        "test-run",
        None,
        Some(table),
    )
    .unwrap();
    assert_eq!(result["findings"], 2);
    for field in ["summary", "coverage", "verification_required"] {
        assert!(result.get(field).is_none());
    }
}

#[test]
fn bound_process_group_and_cleanup_after_leader_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (last, expected) in [("wait", "timeout"), ("exit 0", "success")] {
        fs::write(
            root.join("entry.sh"),
            format!("echo '{{\"findings\":0,\"coverage\":\"complete\"}}'\n(sleep 2 && touch leaked) &\n{last}\n"),
        )
        .unwrap();
        let mut task = personal(&["sh", "entry.sh"]);
        task.timeout = 1;
        let start = Instant::now();
        let result = execute(root, &task, &inspect(root, &task).unwrap()).unwrap();
        assert_eq!(result["outcome"], expected, "{result}");
        assert_eq!(result.get("coverage").is_some(), expected == "success");
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(!root.join("leaked").exists());
    }
}
