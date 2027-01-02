//! Successful top-level data fields. Forms can share common fields.
//! A trailing ? on a key means optional, on a type means nullable.
use serde_json::{Value, json};

const PAGE: &str = "items:array total_items:integer next_cursor:string?";
const JOB: &str = "job_id:string state:string provider:string input_digest:string execution_owner:string history:string acceptance:string capabilities:object observed_at:string next_action:string mode?:string request_id?:string expires_at?:integer output_digest?:string dry_run?:boolean review_id?:string confirm_command?:array result?:string usage?:object reason?:string session_id?:string plan?:object native?:object remote_control?:object";
const CHECKOUT: &str = "workspace:string local_id:string";
const PERSONAL: &str = "mode:string head:string?";
const REVIEW: &str = "mode:string review_id:string confirm_command:array";
const SNAPSHOT: &str = "message:string author:object? team:string connection_id:string workspace_id:string account_id:string base:string head:string has_personal_commits:boolean expected_tree:string paths:array files:integer raw_bytes:integer encoded_bytes:integer exceeds_size_limit:boolean capacity_verified:boolean selection:array remaining_files:integer remaining:array patch:string warnings:array skill_impact:array";
const RECEIPT: &str = "preview_id:string request_id:string status:string base:string commit:string? tree:string? reason:string? alignment?:object alignment_pending?:boolean";
const MEMBER: &str = "operation_id:string workspace_id:string target:string role:string? verified:boolean rotation_recommended?:boolean potentially_exposed?:array";
const DOCTOR: &str = "cli_version:string executable:string managed:boolean git:string? guidance:object agent_entries:array project_entries:array instructions:array workspace:string? mode:string? connections:integer official_skill:array skill_summary:object skills:array warnings:array storage:object schedules:array repository?:object";
const SKILL_DIAGNOSTICS: &str = "name:string workspace:string? skills:array warnings:array schedule:object secret_requirements?:object";
const TASK: &str = "task:string source:string local_id:string enabled:boolean saved_revision:string? loaded_revision:string? autostart_enabled:boolean? service_state:string daemon_ready:boolean dispatch:string backend:string next_run_at:string? catch_up:string overrides?:object recommended_cron?:string recommended_timeout?:integer description?:string cron?:string timeout?:integer inputs?:object active_run?:object last_run:object? active_run_id:string? approval:string blockers:array secrets?:object";
const PLAN: &str = "operation:string local_id:string task:string source:string backend:string blockers:array workspace:string user_id:integer plan:object daemon?:object next_run_at?:string";
const RUN: &str = "local_id:string task:string run_id:string started_at:string scheduled_at:string? trigger:string outcome:string revision:string digest:string confirmation:string? process_group?:integer? finished_at:string duration_ms:integer exit_code:integer? signal:integer? findings:integer? summary?:string coverage?:string verification_required?:boolean cleanup_incomplete:boolean log_warning?:string secrets?:object";
const LAUNCH: &str = "team:string revision:string checked_at:string freshness:string names:array collisions:array stage:string started:boolean";

fn variant(form: &str, parts: &[&str]) -> Value {
    let mut fields = json!({});
    for field in parts.iter().flat_map(|s| s.split_whitespace()) {
        let (name, kind) = field.split_once(':').expect("field:type");
        fields[name.trim_end_matches('?')] = json!({"type":kind.trim_end_matches('?'),"required":!name.ends_with('?'),"nullable":kind.ends_with('?')});
    }
    json!({"form":form,"fields":fields})
}

pub(super) fn output_schema(id: &str) -> Value {
    let one = |fields: &str| vec![variant("result", &[fields])];
    let mut variants = match id {
        "schema" => {
            one("cli_version:string schema_version:integer operations:array exit_codes:array")
        }
        "operator.seed" | "workspace.fill" => one(
            "path:string template:string mode?:string dry_run:boolean created:array would_create:array preserved:array",
        ),
        "operator.bootstrap" => one("workspace_id:string seed:string commands:array verify:string"),
        "workspace.list" | "job.list" => vec![variant("page", &[PAGE])],
        "job.routes" => one("routes:array"),
        "job.submit" => vec![
            variant("review", &[JOB, "review_id:string confirm_command:array"]),
            variant("confirm", &[JOB]),
            variant("dry-run", &[JOB, "dry_run:boolean"]),
        ],
        "job.status" | "job.result" | "job.cancel" | "job.open" | "job.start" | "job.stop"
        | "job.correct" => one(JOB),
        "workspace.forget" => one(
            "path:string forgotten:boolean local_id?:string mode?:string team?:string? connection_id?:string?",
        ),
        "init" => one(
            "path:string local_id:string mode:string created:boolean team?:object secrets?:object",
        ),
        "login" | "whoami" => one(
            "team:string connection_id:string workspace_id:string account_id:string role:string verified:boolean version:integer secrets?:object",
        ),
        "logout" => one(
            "signed_out:boolean remote_confirmed:boolean? operation_id?:string connection_id?:string",
        ),
        "member.role" => vec![
            variant("changed", &[MEMBER]),
            variant("unchanged", &["target:string role:string changed:boolean"]),
        ],
        "member.leave" | "member.revoke" | "member.remove" => vec![
            variant("review", &[REVIEW, "plan:object"]),
            variant("confirm", &[MEMBER]),
        ],
        "member.invite" => one(
            "operation_id:string workspace_id:string invitation_id:string role:string expires_at:string",
        ),
        "doctor" => vec![
            variant("result", &[DOCTOR]),
            variant("skill", &[SKILL_DIAGNOSTICS]),
        ],
        "update" => one(
            "previous_version:string available_version:string active_version:string updated:boolean skill:string skill_updated:boolean pending:boolean guidance:object warnings:array",
        ),
        "cleanup" => one(
            "mode?:string dry_run:boolean candidates:array removed:array protected:array warnings:array retention_days:integer",
        ),
        "repo.add" | "repo.remove" => {
            one("repository:string catalog:string operation:string published:boolean")
        }
        "repo.show" | "repo.ensure" | "repo.sync" => one(
            "id:integer name:string description:string url:string path:string present:boolean branch?:string head?:string dirty?:boolean problem?:string",
        ),
        "skill.list" | "skill.search" => vec![variant("page", &[PAGE, "warnings:array"])],
        "skill.show" => one(
            "name:string description:string source:string entries:array workspace_source:boolean workspace_link:boolean installed:boolean installation:string target:string conflict:boolean content:string resources:array",
        ),
        "skill.install" | "skill.uninstall" => {
            one("mode?:string items:array dry_run:boolean changed:integer")
        }
        "publish" | "status" | "diff" | "sync" => checkout_variants(id),
        id if crate::secret_commands::handles(id) => secret_variants(id),
        id if id.starts_with("daemon.") || id.starts_with("agent.") => resident_variants(id),
        id if id.starts_with("schedule.") && id != "schedule.logs" => schedule_variants(id),
        "schedule.logs" | "repo.list" | "repo.search" | "repo.status" | "member.list"
        | "member.invitations" => one(PAGE),
        _ => unreachable!("Missing data contract for {id}"),
    };
    if matches!(id, "publish" | "schedule.run" | "schedule.enable") {
        let mut apply = variants
            .iter()
            .find(|v| v["form"] == "confirm")
            .unwrap()
            .clone();
        apply["form"] = json!("apply");
        variants.push(apply);
    }
    json!({"variants":variants})
}

fn schedule_variants(id: &str) -> Vec<Value> {
    match id {
        "schedule.show" => vec![variant("result", &[TASK])],
        "schedule.list" | "schedule.status" => {
            let mut forms = vec![variant("page", &[PAGE, "warnings:array local_id:string"])];
            if id == "schedule.status" {
                forms.push(variant("task", &[TASK]));
            }
            forms
        }
        "schedule.add" | "schedule.disable" | "schedule.remove" | "schedule.enable"
        | "schedule.run" => vec![
            if matches!(id, "schedule.enable" | "schedule.run") {
                variant("review", &[PLAN, REVIEW])
            } else {
                variant("dry-run", &[PLAN, "mode:string"])
            },
            variant(
                if matches!(id, "schedule.enable" | "schedule.run") {
                    "confirm"
                } else {
                    "apply"
                },
                &[if id == "schedule.run" {
                    RUN
                } else {
                    "local_id:string task:string enabled:boolean removed:boolean active_run:object? revision:string operation:string next_run_at:string? secrets?:object saved_revision:string loaded_revision:string? autostart_enabled:boolean? service_state:string daemon_ready:boolean dispatch:string blockers:array"
                }],
            ),
        ],
        _ => unreachable!("Missing schedule output contract for {id}"),
    }
}

fn resident_variants(id: &str) -> Vec<Value> {
    let one = |fields: &str| vec![variant("result", &[fields])];
    let invitation = "request_id:string? kind:string dry_run:boolean mode?:string project:string stage:string cancelled:boolean targets:array next_action:string";
    match id {
        id if id.starts_with("daemon.") => one(
            "scope:string backend:string installed_version:string running_version:string? service_state:string autostart_enabled:boolean? pid:integer? daemon_ready:boolean scheduler_ready:boolean listener_ready:boolean active_workers:integer workers_before?:integer? unfinished_workers?:integer? tasks:array routes:array gap:object? blockers:array next_action:string?",
        ),
        "agent.peer-stdio" => one(""),
        "agent.autopilot" => {
            let run = "run:string state:string version:integer mode:string goal:string criteria:array members:array remaining:integer effects:string events:array requests:array review:array";
            vec![
                variant("plan", &[run, "start:object"]),
                variant("run", &[run]),
            ]
        }
        "agent.handoff" => one(
            "desktop:string state:string history:string original_verified:boolean desktop_bound:boolean continuation_verified:boolean next_action:string",
        ),
        "agent.probe" => one(
            "desktop:string mode:string observation:string address_matched?:boolean verified_identity:boolean current_input:boolean authorized:boolean delivery:string missing_proof:array guidance:string",
        ),
        "agent.capabilities" => one(
            "platform:string runtime:string desktops:array runners:array handoff:string quiet:object",
        ),
        "agent.list" | "agent.find" | "agent.inbox" => one(PAGE),
        "agent.invite" => one(invitation),
        "agent.register" | "agent.unregister" => one(
            "peer:object registered:boolean scope:string team:string? listener_ready:boolean wake_up:string pending_removals:integer in_flight:integer",
        ),
        _ => {
            let mut result = one(
                "request_id:string kind:string stage:string sender:object recipient:object issued_at:integer text:string cancelled:boolean reply:object? question_attempt:object? reply_attempt:object? prior_attempts:array team:string? remote:object? listener_ready:boolean next_action:string current_input:boolean authorized:boolean blocker:string?",
            );
            if matches!(id, "agent.status" | "agent.recover" | "agent.cancel") {
                result.push(variant("invitation", &[invitation]));
            }
            result
        }
    }
}

fn secret_variants(id: &str) -> Vec<Value> {
    match id {
        "run" => vec![
            variant("dry-run", &[LAUNCH, "mode:string"]),
            variant("result", &[LAUNCH, "exit_code:integer? signal:integer?"]),
        ],
        "secret.list" => vec![
            variant(
                "names",
                &[
                    "team:string role:string revision:string checked_at:string freshness:string names:array",
                ],
            ),
            variant(
                "viewer",
                &[
                    "team:string role:string revision:string? checked_at:string declarations:array missing:array? status:string",
                ],
            ),
        ],
        "secret.set" | "secret.delete" => vec![variant(
            "result",
            &[
                "team:string revision:string name:string action:string local_updated:boolean affected_tasks:array shell_collision:boolean",
            ],
        )],
        // A revealed value is never a machine-readable response.
        "secret.get" => vec![variant("private-terminal", &[])],
        _ => unreachable!("Missing secret contract for {id}"),
    }
}

fn checkout_variants(id: &str) -> Vec<Value> {
    match id {
        "publish" => vec![
            variant("review", &[CHECKOUT, REVIEW, SNAPSHOT]),
            variant("confirm", &[CHECKOUT, RECEIPT]),
            variant("dry-run", &[CHECKOUT, "mode:string", SNAPSHOT]),
            variant("unchanged", &[CHECKOUT, "mode?:string changed:boolean"]),
        ],
        "status" => vec![
            variant(
                "for",
                &[
                    "operation:string prerequisites_met:boolean? blockers:array next_action:string? authority:string secrets?:object",
                ],
            ),
            variant("preview", &[CHECKOUT, REVIEW, SNAPSHOT]),
            variant("request", &[CHECKOUT, RECEIPT]),
            variant("personal", &[PAGE, CHECKOUT, PERSONAL]),
            variant(
                "team",
                &[
                    CHECKOUT,
                    "base:string? published:string? downloaded:string? head:string? verified:string? last_verified:object? adoption_pending:boolean previews:array requests:array notices:array secrets?:object agent_entry:boolean skills:boolean latest?:string remote_error?:string alignment_pending?:string items?:array total_items?:integer next_cursor?:string? scope?:string",
                ],
            ),
        ],
        "diff" => vec![
            variant("personal", &[CHECKOUT, PAGE, PERSONAL]),
            variant(
                "team",
                &[
                    CHECKOUT,
                    PAGE,
                    "base:string scope:string alignment_pending?:string",
                ],
            ),
            variant(
                "incoming",
                &[
                    CHECKOUT,
                    PAGE,
                    "base:string scope:string target:string patch:string",
                ],
            ),
        ],
        "sync" => vec![
            variant(
                "dry-run",
                &[
                    CHECKOUT,
                    "mode:string base:string? head:string? has_personal_commits:boolean target:string? downloaded:string? verified:string? differences_known:boolean adoption_pending:boolean would_adopt:boolean? mappings?:array warnings?:array remote_error?:string incoming?:string local_overlap?:array",
                ],
            ),
            variant(
                "fetch-only",
                &[
                    CHECKOUT,
                    "target:string downloaded:string adopted:string? secrets?:object",
                ],
            ),
            variant(
                "adopt",
                &[
                    CHECKOUT,
                    "target?:string downloaded:string? adopted:string changed:boolean updated_paths?:array schedules?:array head:string latest:string recovery_ref?:string? agents_md?:boolean skills_directory?:boolean mappings?:array secrets?:object",
                ],
            ),
        ],
        _ => unreachable!(),
    }
}
