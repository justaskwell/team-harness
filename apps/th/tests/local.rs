use serde_json::Value;
use std::{path::Path, process::Command};

fn check(home: &Path, args: &[&str], code: i32) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_th"))
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("GIT_DIR")
        .current_dir(home)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(code), "{args:?} {result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}
#[test]
fn init_without_git_templates_installs_private_excludes() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::write(home.join(".gitconfig"), "[init]\n\ttemplateDir =\n").unwrap();
    check(home, &["init", "project"], 0);
    let repo = home.join("project");
    assert!(repo.join(".git/th/workspace.json").is_file());
    assert_eq!(
        std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap(),
        "/.local/\n/repositories/\n"
    );
}

#[test]
fn discovery_is_offline_and_covers_the_parser() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let doc = check(home, &["schema"], 0);
    let entries = doc["data"]["operations"].as_array().unwrap();
    assert_eq!(entries.len(), 84);
    assert!(entries.iter().any(|op| op["id"] == "agent.handoff"));
    let report = entries
        .iter()
        .find(|row| row["id"] == "agent.capabilities")
        .unwrap();
    assert_eq!(report["effect"], "inspect");
    assert_eq!(report["authority"], "local");
    assert_eq!(report["workspace_required"], false);
    assert!(report.get("team_required").is_none());
    for id in [
        "run",
        "secret.list",
        "secret.get",
        "secret.set",
        "secret.delete",
    ] {
        let item = entries.iter().find(|v| v["id"] == id).unwrap();
        assert_eq!(
            item["authority"],
            if id == "secret.list" {
                "member"
            } else {
                "editor"
            }
        );
        assert_eq!(item["team_required"], true);
        assert_eq!(item["workspace_required"], true);
        let status = check(home, &["status", "--for", id], 0);
        assert_eq!(status["data"]["blockers"][0]["code"], "WORKSPACE_REQUIRED");
    }
    for id in ["skill.install", "skill.uninstall"] {
        let item = entries.iter().find(|v| v["id"] == id).unwrap();
        assert_eq!(item["authority"], "local");
        assert_ne!(item["effect"], "inspect");
        assert_eq!(
            item["unattended_forms"][0]["select_one"],
            serde_json::json!(["names", "all"])
        );
        assert_eq!(
            check(home, &["status", "--for", id], 0)["data"]["blockers"][0]["code"],
            "WORKSPACE_REQUIRED"
        );
    }
    let forget = entries
        .iter()
        .find(|v| v["id"] == "workspace.forget")
        .unwrap();
    assert_eq!(forget["authority"], "local");
    assert_ne!(forget["effect"], "inspect");
    assert!(
        forget["arguments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["flag"] == "stale" && a["takes_value"] == true)
    );
    for row in entries {
        let id = row["id"].as_str().unwrap();
        let mut args = vec!["schema"];
        args.extend(id.split('.'));
        assert_eq!(check(home, &args, 0)["data"]["operations"][0], *row);
        assert!(
            row["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["id"] == "json")
        );
    }
    assert_eq!(
        check(home, &["status", "--for", "publish"], 0)["data"]["prerequisites_met"],
        false
    );
    for args in [
        &["schema", "unknown"][..],
        &["status", "--for", "unknown"],
        &["publish", "--all", "AGENTS.md"],
        &["publish", "--confirm", "p", "--dry-run"],
        &["init"],
        &["workspace", "forget"],
        &["workspace", "forget", ".", "--workspace", "."],
    ] {
        check(home, args, 2);
    }
    assert!(home.read_dir().unwrap().next().is_none());
}
#[test]
fn installer_transfer_budget_and_retry() {
    let status = Command::new("python3")
        .args(["-IB", "tests/download_fixture.py"])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn claude_entries_stay_with_the_selected_checkout() {
    let status = Command::new("python3")
        .args(["-IB", "tests/claude_projects.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the offline Claude project fixture");
    assert!(status.success());
}

#[test]
fn skill_readiness_is_static_and_source_specific() {
    let status = Command::new("python3")
        .args(["-IB", "tests/skill_readiness.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .expect("run the isolated Skill readiness fixture");
    assert!(status.success());
}

#[test]
fn local_workflows_and_distribution() {
    let status = Command::new("python3")
        .args(["-B", "tests/local_fixture.py", env!("CARGO_BIN_EXE_th")])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn operations_describe_actual_targets_and_symmetric_conflicts() {
    let home = tempfile::tempdir().unwrap();
    let doc = check(home.path(), &["schema"], 0);
    let index = check(home.path(), &["schema", "--index"], 0);
    for (i, row) in doc["data"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let id = row["id"].as_str().unwrap();
        assert_eq!(
            row["group"],
            if id.starts_with("operator.") {
                "operator"
            } else {
                "member"
            }
        );
        assert_eq!(row["group"], index["data"]["operations"][i]["group"]);
        let args = row["arguments"].as_array().unwrap();
        let arg = |key: &str| args.iter().find(|a| a["id"] == key).unwrap();
        if id == "secret.list" {
            assert_eq!(arg("show")["flag"], "show");
            assert_eq!(arg("show")["takes_value"], false);
            assert_eq!(arg("show")["required"], false);
            assert!(row["interaction"].as_str().unwrap().contains("--show"));
        }
        assert_eq!(
            args.iter().any(|a| a["id"] == "workspace"),
            !id.starts_with("agent.")
                && !id.starts_with("daemon.")
                && !matches!(
                    id,
                    "init"
                        | "workspace.forget"
                        | "operator.seed"
                        | "operator.bootstrap"
                        | "job.routes"
                )
        );
        if id == "schedule.add" {
            assert_eq!(
                arg("task")["description"],
                "Personal task name (unqualified)"
            );
        }
        if id == "publish" {
            for (a, b) in [
                ("paths", "all"),
                ("paths", "confirm"),
                ("worktree", "staged"),
                ("worktree", "confirm"),
            ] {
                assert!(
                    arg(a)["conflicts"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v == b)
                );
            }
        }
        for a in args {
            for b in a["conflicts"].as_array().unwrap() {
                assert!(
                    arg(b.as_str().unwrap())["conflicts"]
                        .as_array()
                        .unwrap()
                        .contains(&a["id"])
                );
            }
        }
        let variants = row["output_schema"]["variants"].as_array().unwrap();
        assert_ne!(variants.len(), 0);
        for variant in variants {
            for field in variant["fields"].as_object().unwrap().values() {
                assert!(field["required"].is_boolean() && field["nullable"].is_boolean());
                assert!(matches!(
                    field["type"].as_str().unwrap(),
                    "integer" | "string" | "boolean" | "object" | "array"
                ));
            }
        }
    }
}

#[test]
fn old_and_new_unattended_forms_match_the_parser() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let schema = check(home, &["schema"], 0);
    for op in schema["data"]["operations"].as_array().unwrap() {
        let id = op["id"].as_str().unwrap();
        let flags = op["arguments"].as_array().unwrap();
        let has = |flag: &str| flags.iter().any(|a| a["id"] == flag);
        let reviewed = matches!(
            id,
            "publish"
                | "job.submit"
                | "schedule.enable"
                | "schedule.run"
                | "member.revoke"
                | "member.remove"
                | "member.leave"
        );
        assert_eq!(
            op["action_kind"],
            if reviewed { "reviewed" } else { "direct" }
        );
        assert_eq!(has("review"), reviewed);
        assert_eq!(has("confirm"), reviewed);
        let applies = matches!(id, "publish" | "schedule.run" | "schedule.enable");
        assert_eq!(
            has("apply"),
            applies || matches!(id, "secret.set" | "secret.delete")
        );
        assert_eq!(
            has("with-secrets"),
            matches!(id, "schedule.run" | "schedule.enable")
        );
        if id == "secret.set" {
            assert_eq!(
                op["unattended_forms"][0]["required"],
                serde_json::json!(["name", "stdin", "apply"])
            );
        }
        if applies {
            assert_eq!(op["unattended_forms"][2]["required"][0], "apply");
            for flags in [
                &["--apply", "--review"][..],
                &["--apply", "--confirm", "id"],
            ] {
                let mut args = id.split('.').collect::<Vec<_>>();
                args.extend(flags);
                check(home, &args, 2);
            }
        }
        if reviewed {
            assert_eq!(has("dry-run"), matches!(id, "publish" | "job.submit"));
            assert_eq!(
                op["unattended_forms"][1]["required"],
                serde_json::json!(["confirm"])
            );
            let mut args = id.split('.').collect::<Vec<_>>();
            args.extend(["--review", "--confirm", "unexpected"]);
            check(home, &args, 2);
        }
    }
    for args in [
        &["publish", "--all", "--dry-run", "--apply"][..],
        &["publish", "--all", "--dry-run", "--review"],
        &["member", "leave", "--apply"],
        &["secret", "set", "NAME", "--stdin"],
        &["secret", "set", "NAME", "--apply"],
        &["secret", "get", "NAME", "--apply"],
        &["schedule", "run", "--with-secrets", "--confirm", "old"],
        &["schedule", "enable", "--with-secrets", "--confirm", "old"],
        &["schedule", "run", "job", "--confirm", "old"],
        &[
            "schedule",
            "enable",
            "--cron",
            "0 9 * * *",
            "--confirm",
            "id",
        ],
        &["member", "remove", "name", "--confirm", "name"],
        &["cleanup", "--review"],
    ] {
        check(home, args, 2);
    }
    assert!(home.read_dir().unwrap().next().is_none());
}

#[test]
fn jobs_require_one_explicit_action_and_a_scoped_request() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let doc = check(home, &["schema", "job"], 0);
    let entries = doc["data"]["operations"].as_array().unwrap();
    assert_eq!(entries.len(), 10);
    for row in entries {
        let id = row["id"].as_str().unwrap();
        assert_eq!(row["authority"], "local");
        assert_eq!(row["workspace_required"], id != "job.routes");
        assert_eq!(
            row["effect"] == "inspect",
            !matches!(
                id,
                "job.submit" | "job.cancel" | "job.start" | "job.stop" | "job.correct"
            )
        );
    }
    let op = entries.iter().find(|v| v["id"] == "job.submit").unwrap();
    assert_eq!(op["stdin"]["max_bytes"], 65536);
    assert_eq!(op["stdin"]["schema"]["additionalProperties"], false);
    let fields = &op["stdin"]["schema"]["properties"];
    assert_eq!(fields["history"]["default"], "temporary");
    assert_eq!(fields["timeout"]["minimum"], 15);
    assert_eq!(fields["timeout"]["maximum"], 900);
    let input = &op["stdin"]["schema"];
    assert_eq!(input["else"]["properties"]["timeout"]["maximum"], 180);
    assert_eq!(input["then"]["properties"]["timeout"]["minimum"], 30);
    assert_eq!(op["hard_spend_cap"], false);
    let token = "55140411-ca77-4d11-9f5b-e657b4e99eda";
    for args in [
        &["job", "submit"][..],
        &["job", "submit", "--apply"],
        &["job", "submit", "--review", "--dry-run"],
        &["job", "submit", "--review", "--confirm", token],
        &["job", "submit", "--dry-run", "--confirm", token],
        &["job", "submit", "--confirm", "not-an-id"],
        &["job", "open", "00000000-0000-0000-0000-000000000000"],
    ] {
        assert_eq!(check(home, args, 2)["code"], "INVALID_ARGUMENT");
    }
    assert_eq!(
        check(home, &["job", "routes", "--workspace", "."], 2)["code"],
        "INVALID_TARGET"
    );
    assert!(home.read_dir().unwrap().next().is_none());
}

#[test]
fn discovery_separates_public_profiles_from_private_invitations() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let doc = check(home, &["schema"], 0);
    let entries = doc["data"]["operations"].as_array().unwrap();
    for id in ["agent.list", "agent.find", "agent.invite"] {
        let op = entries.iter().find(|v| v["id"] == id).unwrap();
        assert_eq!(op["workspace_required"], false);
        assert_eq!(op["authority"], "local");
        assert_eq!(op["effect"] == "inspect", id != "agent.invite");
        if id != "agent.invite" {
            assert_eq!(
                check(home, &["status", "--for", id], 0)["data"]["prerequisites_met"],
                true
            );
        }
    }
    assert!(!entries.iter().any(|v| v["id"] == "agent.bindings"));
    assert!(home.read_dir().unwrap().next().is_none());
}
