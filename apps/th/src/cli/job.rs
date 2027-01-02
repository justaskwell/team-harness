//! Independent jobs belong to the local OS user and a single workspace.
use super::{Command, arg, command, effect, flag, opt, paged, pilot};
use clap::ArgGroup;
use serde_json::{Value, json};

pub(super) fn uuid(value: &str) -> Result<String, &'static str> {
    th_mailbox::valid_id(value)
        .then(|| value.to_owned())
        .ok_or("Expected a canonical, non-nil UUID")
}

fn job_id() -> clap::Arg {
    arg("job_id", "Job UUID from the original request").value_parser(uuid)
}

fn control(name: &'static str, about: &'static str) -> Command {
    command(name, about).arg(job_id()).arg(
        opt("turn", "Exact turn number from job status, from 1 to 8")
            .required(true)
            .value_name("N")
            .value_parser(clap::value_parser!(u64).range(1..=8)),
    )
}

fn controls() -> [Command; 3] {
    [
        command("start", "Release the approved first turn in a waiting Claude session")
            .arg(job_id())
            .after_help(
                "Only for a confirmed Remote Control job with wait_for_start set to true.\n\
                 Use th job open <job_id> --verify and locate the matching session in Claude Desktop.\n\
                 Then run th job start <job_id> without stdin. This sends the frozen input once and\n\
                 can consume model usage. It never creates a session or opens Desktop.\n\
                 Check th job status <job_id> to verify delivery.",
            ),
        control("stop", "Request interruption of one active Claude turn")
            .after_help(
                "Check th job status for a confirmed interruption and inspect partial effects. \
                 The session can accept a new turn only when idle. Use th job cancel to end the job.",
            ),
        control("correct", "Request a new turn on the same idle Claude session")
            .arg(
                opt("request-id", "A new UUID for this correction. Reuse it only for the identical request")
                    .value_name("UUID")
                    .required(true)
                    .value_parser(uuid),
            )
            .after_help(
                "Use --turn to name the last answered or interrupted turn. Check prior effects first.\n\
                 Pipe one JSON object such as {\"text\":\"Check the corrected total.\"} on stdin.\n\
                 Supply one printable line of at most 1200 UTF-8 bytes without surrounding whitespace,\n\
                 a leading / or ! or a trailing backslash.\n\
                 The new turn can consume model usage and syncs to the same Anthropic account.\n\
                 Check th job status before retrying. Never replace the request ID after uncertain delivery.",
            ),
    ]
}

pub(super) fn group() -> Command {
    let routes = command("routes", "Inspect independent execution options offline")
        .arg(
            opt("workspace", "Unsupported for route inspection")
                .global(true)
                .hide(true),
        )
        .after_help(
            "Shows build support without a workspace, login check, model call or permission grant.",
        );
    let submit = command(
        "submit",
        "Preview, review or confirm one independent text job",
    )
    .arg(
        flag(
            "dry-run",
            "Preview one request from stdin without saving it or checking the account",
        )
        .conflicts_with_all(["review", "confirm"]),
    )
    .arg(flag(
        "review",
        "Check eligibility and save the request from stdin without starting a turn",
    ))
    .arg(
        opt(
            "confirm",
            "Authorize the saved job with its review UUID. Omit stdin",
        )
        .value_name("UUID")
        .value_parser(uuid)
        .conflicts_with("review"),
    )
    .group(
        ArgGroup::new("action")
            .args(["dry-run", "review", "confirm"])
            .required(true),
    )
    .after_help(format!(
        "For --dry-run or --review, pipe one JSON object of up to {} bytes.\n\
             Supply these fields and omit any others.\n\n\
             request_id  Canonical non-nil UUID for this job\n\
             provider    codex, claude or agy. Check th job routes for availability.\n\
             binary      Absolute path to a trusted executable\n\
             profile     Absolute path to a private provider directory\n\
             goal        Up to 2048 UTF-8 bytes\n\
             material    Approved text, up to 16384 UTF-8 bytes\n\
             reader_revision  Optional local Claude Code registration UUID for one-hour receipt access\n\
             timeout     15 to 180 seconds, or 30 to 900 for Claude Remote Control\n\
             history     Optional. Use temporary (default) or native where supported.\n\
             remote_control  Required for Claude only. Enables one supervised Claude Code CLI session on macOS.\n\n\
             Claude Remote Control requires provider claude, history native and no reader_revision.\n\
             Set remote_control to {{\"sync\":true,\"project\":\"/absolute/trusted/project\",\"max_turns\":2}}.\n\
             Use a separate signed-in profile and a trusted, empty Git project. Supply all three\n\
             fields. Choose 1 to 8 turns including the first and any follow-ups from Desktop.\n\
             The CLI stays local. Connected devices can send input.\n\
             Confirmation authorizes syncing inputs, replies and project metadata to the same\n\
             Anthropic account. Desktop access can require separate device verification.\n\
             By default the first turn starts automatically. To watch it from the beginning,\n\
             add \"wait_for_start\":true inside remote_control. Confirmation then connects the\n\
             session and holds the frozen input. Use th job open <job_id> --verify, locate the\n\
             matching session in Claude Desktop, then run th job start <job_id>.\n\
             Goal, one space and material must form a single printable line of at most 1200 UTF-8\n\
             bytes without surrounding whitespace, a leading / or ! or a trailing backslash.\n\n\
             Checking eligibility can contact the provider. Confirmation can consume\n\
             model usage. No hard spending cap is available.\n\n\
             th job submit --dry-run --json < request.json\n\
             th job submit --review --json < request.json\n\n\
             After approval, run the returned --confirm command in the same workspace.\n\
             Check th job status <job_id> after interruption.",
        pilot::MAX_INPUT
    ));
    let open = command(
        "open",
        "Show exact native recovery guidance without launching or resuming a session",
    )
    .arg(job_id())
    .arg(flag(
        "verify",
        "Check the active Claude session or completed Codex history. Can contact the provider. Never opens Desktop or takes control",
    ));
    command("job", "Review and track private background work in this workspace")
        .subcommand_required(true)
        .before_help("Check support with th job routes. Inspect the request format with th schema job.submit --json.")
        .subcommands([routes, paged(command("list", "List this workspace's private jobs")), submit])
        .subcommands(controls())
        .subcommands([
            ("status", "Inspect the saved job state without waking the worker"),
            ("result", "Read the private result and available usage for one job"),
            ("cancel", "Request cancellation and preserve the job and any saved result"),
        ].map(|(name, about)| command(name, about).arg(job_id())))
        .subcommand(open)
        .after_help("Local receipts belong to this OS user. All commands except th job routes need a registered workspace.\nReview model usage and provider synchronization before confirming. Use th agent for an existing desktop conversation.")
}

fn input_schema() -> Value {
    json!({
        "type":"object","additionalProperties":false,
        "required":["request_id","provider","binary","profile","goal","material","timeout"],
        "properties":{
            "request_id":{"type":"string","format":"uuid","description":"Canonical non-nil UUID chosen by the caller. Reuse it only for the same request."},
            "provider":{"type":"string","enum":["codex","claude","agy"]},
            "binary":{"type":"string","pattern":"^/","description":"Absolute path to the trusted executable."},
            "profile":{"type":"string","pattern":"^/","description":"Absolute path to the private provider profile."},
            "goal":{"type":"string","minLength":1,"description":"Up to 2048 UTF-8 bytes."},
            "material":{"type":"string","minLength":1,"description":"Approved text up to 16384 UTF-8 bytes."},
            "reader_revision":{"type":"string","format":"uuid","description":"Optional. Allows one registered local Claude Code project conversation to read status and results for one hour from review."},
            "timeout":{"type":"integer","minimum":15,"maximum":900,"description":"Execution timeout in seconds. Use 15 to 180 normally or 30 to 900 with remote_control."},
            "history":{"type":"string","enum":["temporary","native"],"default":"temporary"},
            "remote_control":{
                "type":"object","additionalProperties":false,
                "description":"One supervised Claude Code CLI session on macOS. Use a separate signed-in profile. Goal, a space and material must form one printable line up to 1200 UTF-8 bytes without surrounding whitespace, a leading / or ! or a trailing backslash.",
                "required":["sync","project","max_turns"],
                "properties":{
                    "sync":{"type":"boolean","const":true,"description":"Confirmation authorizes syncing inputs, replies and project metadata to the same Anthropic account."},
                    "project":{"type":"string","pattern":"^/","description":"Canonical absolute ASCII path up to 200 bytes, without colons or control characters, to a separate trusted empty Git project."},
                    "max_turns":{"type":"integer","minimum":1,"maximum":8,"description":"Includes the initial turn and follow-ups from connected devices. No hard spending cap."},
                    "wait_for_start":{"type":"boolean","default":false,"description":"Connect without sending the first turn. Locate the matching session in Claude Desktop, then use th job start <job_id> to release the approved input once."}
                }
            }
        },
        "if":{"required":["remote_control"]},
        "then":{
            "required":["history"],
            "not":{"required":["reader_revision"]},
            "properties":{"provider":{"const":"claude"},"history":{"const":"native"},"timeout":{"minimum":30,"maximum":900}}
        },
        "else":{"properties":{"timeout":{"minimum":15,"maximum":180},"provider":{"not":{"const":"claude"}}}}
    })
}

pub(super) fn forms(id: &str, v: &mut Value) {
    v["workspace_required"] = json!(id != "job.routes");
    v["scope"] = json!("os_user");
    if id == "job.submit" {
        v["stdin"] = json!({
            "required_for":["dry-run","review"], "max_bytes":pilot::MAX_INPUT,
            "schema":input_schema()
        });
        v["unattended_forms"] = json!([
            {"required":["review","stdin"],"effect":"check eligibility and save a review without starting a turn"},
            {"required":["confirm"],"effect":effect(id)},
            {"required":["dry-run","stdin"],"effect":"inspect without saving or checking the account"}
        ]);
        v["hard_spend_cap"] = json!(false);
    } else if id == "job.start" {
        v["unattended_forms"] = json!([{"required":["job_id"],"effect":effect(id)}]);
        v["hard_spend_cap"] = json!(false);
    } else if id == "job.stop" {
        v["unattended_forms"] = json!([{"required":["job_id","turn"],"effect":effect(id)}]);
    } else if id == "job.correct" {
        v["stdin"] = json!({
            "required":true,"max_bytes":pilot::MAX_INPUT,
            "schema":{
                "type":"object","additionalProperties":false,"required":["text"],
                "properties":{"text":{"type":"string","minLength":1,"maxLength":1200,
                    "description":"One printable line up to 1200 UTF-8 bytes without surrounding whitespace, a leading / or ! or a trailing backslash."}}
            }
        });
        v["unattended_forms"] =
            json!([{"required":["job_id","turn","request-id","stdin"],"effect":effect(id)}]);
        v["hard_spend_cap"] = json!(false);
    }
}
