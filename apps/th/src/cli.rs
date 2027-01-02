mod contracts;
mod job;
pub(crate) mod pilot;
mod resident;
use crate::{Error, Result};
use clap::{Arg, ArgAction, ArgMatches, Command};
pub(crate) use pilot::autopilot_input;
pub(crate) use resident::{QUIET_READS, QUIET_UNAVAILABLE, quiet_blocked};
use serde_json::{Value, json};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}
fn opt(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name).long(name).help(help)
}
fn arg(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name).required(true).help(help)
}
fn paths() -> Arg {
    arg("paths", "Files or directories relative to the workspace")
        .required(false)
        .num_args(1..)
}
fn command(name: &'static str, about: &'static str) -> Command {
    Command::new(name).about(about)
}
fn scope(c: Command) -> Command {
    c.arg(opt("team", "Connection alias or ID"))
}
fn paged(c: Command) -> Command {
    c.arg(opt("limit", "Rows per page (default 50)"))
        .arg(opt("cursor", "Opaque position from the previous page"))
}
fn role() -> Arg {
    arg("role", "Target role").value_parser(["editor", "viewer"])
}
fn review() -> Arg {
    flag(
        "review",
        "Save a review for later confirmation without applying it",
    )
}
fn apply() -> Arg {
    flag("apply", "Proceed without prompting or a separate review")
        .conflicts_with_all(["review", "confirm"])
}
fn confirm() -> Arg {
    opt(
        "confirm",
        "Apply the saved review by ID without repeating action inputs",
    )
    .conflicts_with("review")
}
fn subject(input: Arg) -> Arg {
    input
        .required(false)
        .required_unless_present("confirm")
        .conflicts_with("confirm")
}
fn member() -> Command {
    let group = command("member", "Manage the connected team").subcommand_required(true);
    group.subcommands([
        paged(scope(command("list", "List members and roles"))),
        scope(command("invite", "Create a single-use invitation as Owner"))
            .arg(role().long("role").required(false).default_value("editor")),
        paged(scope(command(
            "invitations",
            "List open invitations without credentials",
        ))),
        scope(command("revoke", "Cancel a single invitation"))
            .arg(subject(arg("invitation", "Invitation ID")))
            .arg(review())
            .arg(confirm()),
        scope(command("role", "Assign Editor or Viewer access"))
            .arg(arg("member", "Member ID or unique name"))
            .arg(role()),
        scope(command(
            "remove",
            "Remove a member and revoke future access",
        ))
        .arg(subject(arg("member", "Member ID or unique name")))
        .arg(review())
        .arg(confirm()),
        scope(command("leave", "Leave the team and keep local files"))
            .arg(review())
            .arg(confirm()),
    ])
}
fn resources() -> [Command; 2] {
    let repo = command("repo", "Find code or manage a checkout")
        .before_help(
            "Find a project: th repo search login\nGet its code:   th repo ensure example/gateway",
        )
        .subcommand_required(true)
        .subcommand(paged(
            command(
                "search",
                "Match all terms across repository name and purpose",
            )
            .arg(arg("keyword", "Search text")),
        ))
        .subcommand(
            command("ensure", "Clone or reuse the verified project")
                .arg(arg("repository", "GitHub owner/repository")),
        )
        .subcommand(paged(command("list", "List registered repositories")))
        .subcommand(paged(command(
            "status",
            "Inspect existing checkouts without fetching",
        )))
        .subcommands(
            [
                ("show", "Show one catalog entry and local state"),
                ("add", "Register a GitHub repository in the local catalog"),
                (
                    "remove",
                    "Delist a repository locally, retaining its checkout",
                ),
                (
                    "sync",
                    "Fast-forward the clean default branch of one project",
                ),
            ]
            .map(|(name, about)| {
                let cmd = command(name, about).arg(arg("repository", "GitHub owner/repository"));
                if name == "add" {
                    cmd.arg(opt(
                        "description",
                        "Local purpose, defaults to the GitHub description",
                    ))
                } else {
                    cmd
                }
            }),
        );
    let selection = |c: Command| {
        c.arg(
            Arg::new("names")
                .num_args(1..)
                .help("One or more workspace Skill names"),
        )
        .arg(flag("all", "Select all in this workspace").conflicts_with("names"))
        .arg(dry())
    };
    let skill = command("skill", "Inspect Skills or manage user links to a workspace")
        .subcommand(selection(command("install","Link trusted workspace Skills into ~/.agents/skills"))
            .arg(opt("replace-from","For one name only, replace a link to this exact absolute source directory").conflicts_with("all"))
            .after_help("In a terminal, omit names to choose. With --json, supply names or --all. On SKILL_CONFLICT inspect both copies with th skill show <name> --source <directory>. Preserve personal files. Only switch a known link with --replace-from <old-directory> after approval. Verify workspace_link and conflict in th skill list --json."))
        .subcommand(selection(command("uninstall","Remove only user links to this workspace, keeping the Skills"))
            .after_help("Specify names or --all. Use --dry-run to check which links would be removed."))
        .subcommand_required(true)
        .subcommand(paged(command(
            "list",
            "List Skill sources, user links and conflicts",
        )))
        .subcommand(paged(
            command("search", "Match all terms across names, descriptions, tags and keywords").arg(arg("keyword", "Search text")),
        ))
        .subcommand(
            command("show", "Read one skill and list its resources")
                .arg(arg("name", "Skill name"))
                .arg(opt("source", "Choose an exact skill directory")),
        );
    [repo, skill]
}
fn dry() -> Arg {
    flag("dry-run", "Inspect without writing or saving a review")
}
fn secret() -> Command {
    let name = || arg("name", "Team environment variable name");
    let authorize = || flag("apply", "Authorize this team-wide change without prompting");
    let privacy = "Only Owners and Editors can view values. Turn off recording and screen sharing. Both stdin and stdout must be terminals. Omit --json and --non-interactive when viewing values.";
    command("secret", "Manage the current team's encrypted environment")
        .subcommand_required(true)
        .subcommands([
            command("list", "List team variable names by default or inspect declared gaps as a Viewer")
                .arg(flag("show", "Show every team NAME=value immediately in a private terminal (Owner or Editor)"))
                .after_help(privacy),
            command("get", "Show one team value immediately in a private terminal")
                .arg(name())
                .after_help(privacy),
            command("set", "Create or replace a team variable using hidden terminal input")
                .arg(name())
                .arg(flag("stdin", "Read the exact UTF-8 value from a pipe or file, including trailing newlines. Requires --apply").requires("apply"))
                .arg(authorize().requires("stdin"))
                .after_help("Never pass a value in arguments. For trusted automation, use --stdin --apply. Empty input stores an empty value."),
            command("delete", "Remove a team variable after reviewing its impact")
                .arg(name())
                .arg(authorize()),
        ])
}
fn run() -> Command {
    command("run", "Run a program with team variables, keeping existing environment values")
        .arg(flag("dry-run", "Show the local revision, names and team variables skipped because an environment value already exists"))
        .arg(arg("program", "After -- pass a program and its literal arguments, including any child options")
            .num_args(1..).last(true).value_parser(clap::value_parser!(std::ffi::OsString)))
        .after_help("Example: th run -- python3 tools/check.py --json\nExisting environment values win, even when empty. The program and its descendants can read all other team entries. Only run trusted code.\nUse --json before -- for one result with the child exit status and no child output.")
}
fn schedule() -> Command {
    let name = || arg("task", "Personal name or exact skill/task");
    let cron = || {
        opt(
            "cron",
            "Local minute, hour, day, month and weekday (Sunday 0)",
        )
    };
    let timeout = || {
        opt(
            "timeout",
            "Maximum run time in seconds (1-86400, default 300)",
        )
    };
    let reviewed = |c: Command| {
        let verb = c.get_name().to_owned();
        c.arg(apply())
            .arg(review())
            .arg(confirm())
            .arg(flag("with-secrets", "Add team variables to the restricted task environment. Existing task values win. Discard raw output").conflicts_with("confirm"))
            .arg(subject(name()))
            .before_help(format!("Try th schedule {verb} health with an existing task. See th schedule list for names."))
            .after_help("Confirm in the terminal or pass --apply for an authorized action. To decide later, use --review and then --confirm <review-id>.\nEach start passes the run ID to the child as TH_RUN_ID.")
    };
    let direct = |c: Command| c.arg(dry());
    command("schedule", "Run a task once or set a local schedule")
        .before_help("Find a task: th schedule list\nRun once:    th schedule run health\nRepeat:      th schedule enable health")
        .subcommand_required(true)
        .subcommands([
            paged(command("list","List personal tasks and Skill suggestions").arg(opt("source","Filter by task origin").value_parser(["personal","skill"]))),
            command("show","Inspect launch inputs, timing, approval and blockers").arg(name()),
            direct(command("add","Save a disabled personal command").arg(arg("task", "Personal task name (unqualified)")).arg(cron().required(true)).arg(timeout())
                .arg(arg("program","After -- pass a program and literal arguments, including any child options").num_args(1..).last(true))),
            reviewed(command("enable","Enable a recurring task or update its timing").arg(cron().conflicts_with("confirm")).arg(timeout().conflicts_with("confirm"))),
            direct(command("disable","Revoke future starts of this task").arg(name())),
            direct(command("remove","Retire local settings while keeping Skill files").arg(name())),
            reviewed(command("run","Run once without changing the schedule")),
            paged(command("status","Compare saved and loaded revisions, daemon readiness and run results").arg(name().required(false))),
            paged(command("logs","Inspect recent runs, including reported coverage and verification needs, newest first")
                .arg(arg("task", "Personal name or skill/task. Required unless --failed is set")
                    .required(false).required_unless_present("failed"))
                .arg(opt("run","Filter by one run ID"))
                .arg(flag("failed", "Only failed or timed-out runs. Omit the task to search this workspace"))),
        ])
        .after_help("Example: th schedule add health --cron '0 9 * * *' -- th doctor --json\nAdding a task leaves it disabled. Enablement saves approval. Start dispatch separately with th daemon start or th daemon enable. Check th schedule status for timing, last results and any steps needed to resume.")
}
fn publish() -> Command {
    let confirmation =
        confirm().conflicts_with_all(["paths", "all", "staged", "worktree", "message"]);
    command("publish", "Share selected changes with your team and preview Skill impact")
        .before_help("Choose files: th publish\nShare a new file or directory: th publish Makefile tools/checks\nCheck the proposed Skill files, dependencies and schedule impact before confirming.")
        .arg(apply())
        .arg(dry().conflicts_with_all(["review","confirm","apply"]))
        .arg(paths())
        .arg(flag("all", "Select changes to default paths and files in the adopted team version").conflicts_with("paths"))
        .arg(flag("staged", "Use the index").conflicts_with("worktree"))
        .arg(flag("worktree", "Use working files"))
        .arg(opt("message", "Publication message").short('m'))
        .arg(review())
        .arg(confirmation)
        .after_help("Automation: th publish repositories.yaml --apply --json\nDecide later: save with --review and use the returned --confirm command.\nInterrupted? Run th status before retrying.")
}
fn status() -> Command {
    paged(command("status", "See local changes and unfinished work"))
        .before_help("After an interrupted publication, run th status to check the result.")
        .arg(
            opt("preview", "Inspect a frozen preview")
                .conflicts_with_all(["request", "for", "limit", "cursor"]),
        )
        .arg(
            opt("request", "Check a receipt without sending content")
                .conflicts_with_all(["for", "limit", "cursor"]),
        )
        .arg(
            opt("for", "Check prerequisites of one operation")
                .conflicts_with_all(["limit", "cursor"]),
        )
}
fn sync() -> Command {
    command(
        "sync",
        "Fetch and adopt the team version, keeping personal changes",
    )
    .arg(dry().conflicts_with_all(["fetch-only", "to"]))
    .arg(flag("fetch-only", "Download without adoption").conflicts_with("to"))
    .arg(opt("to", "Adopt a reviewed full commit ID"))
        .after_help("After updating, you can confirm affected recurring Skill tasks together. Declining keeps the update. Non-interactive sync reports affected tasks without renewing them. For an exact version, use --fetch-only, inspect th diff --incoming, then use --to <commit>.")
}
fn operator() -> Command {
    command(
        "operator",
        "Prepare a team with a private seed, operator access and the lead’s browser sign-in",
    )
    .hide(true)
    .subcommand_required(true)
    .subcommand(command("seed", "Write the built-in workspace template to a new or empty directory")
        .arg(arg("directory", "Local seed directory before Git initialization"))
        .after_help("Review the files, initialize Git and push the reviewed commit to the private repository before th operator bootstrap."))
    .subcommand(
        command(
            "bootstrap",
            "Check a private seed and establish the first Owner in a private terminal",
        )
        .arg(opt("space", "Cell Space name").required(true))
        .arg(opt("cell", "Cell service name").required(true))
        .arg(opt("realm", "Configured Realm UUID").required(true))
        .arg(opt("repository", "Private GitHub OWNER/REPO").required(true))
        .arg(opt("branch", "Seed branch").required(true))
        .arg(opt("seed", "Local full checkout of the pushed seed").required(true))
        .arg(opt(
            "application",
            "Disambiguate the Google Web application",
        ))
        .arg(opt("create", "Create or resume a new Workspace by name").conflicts_with("reuse"))
        .arg(opt("reuse", "Reuse a listed Workspace by exact ID")),
    )
}

pub fn cli() -> Command {
    let discover = command("schema", "Discover installed operations offline")
        .arg(flag("index", "Return compact operation summaries"))
        .arg(
            Arg::new("command")
                .num_args(1..)
                .help("Operation or group, dotted or space separated"),
        );
    let workspaces = command("workspace", "Manage local workspaces and templates")
        .subcommand_required(true)
        .subcommand(paged(command("list", "List local workspaces and bindings")))
        .subcommand(command("fill", "Add missing workspace template files without replacing existing files")
            .arg(dry())
            .after_help("Preview with --dry-run. Includes deleted paths and the example Skill. Review local changes before sharing. No staging, commit or publication."))
        .subcommand(
            command(
                "forget",
                "Remove a local registration and keep all files and sessions",
            )
            .arg(arg("directory", "Exact workspace root, even if missing"))
            .arg(
                opt(
                    "stale",
                    "Require this local ID and a missing or empty directory",
                )
                .value_name("local-id"),
            ),
        );
    let login = command("login", "Verify a connection or sign in to a team")
        .before_help("Run th login and paste your team URL or invitation when asked.")
        .arg(Arg::new("target").help("Team URL or invitation link (omit to type or paste)"))
        .arg(opt("application", "Choose one discovered application"));
    let init = scope(command(
        "init",
        "Start from the workspace template or join a verified team",
    ))
    .arg(arg(
        "directory",
        "New or existing root. A stale registration requires separate confirmation",
    ));
    let init = init.before_help("Personal workspace: th init ~/my-harness\nTeam workspace:     th init ~/atlas --team atlas (use the name from th login)")
        .after_help("Use th workspace fill --dry-run to check for missing template files in an existing workspace.\nOn STALE_REGISTRATION check the path, team and mode. Resume a moved checkout in place. For an authorized fresh start, use the returned forget_args including --stale, then retry_args. Forget retires schedules and removes the registration.");
    let diff = paged(command("diff", "Compare local layers or incoming changes"))
        .arg(flag(
            "incoming",
            "Compare the downloaded target against the adopted base",
        ))
        .arg(paths());
    let check = command("doctor", "Inspect agent entry points, Git and local setup")
        .arg(opt("repo", "Check access to a registered GitHub project"))
        .arg(opt("skill", "Use a Skill name to inspect its sources, references, declared tools, check entry and schedules without executing it")
            .conflicts_with("repo"))
        .after_help("Run in a task checkout to locate project and workspace guidance. Observed paths cannot prove a desktop loaded them. Use th doctor --skill NAME to locate each SKILL.md and inspect dependencies.");
    let main = Command::new("th")
        .version(VERSION)
        .about(env!("CARGO_PKG_DESCRIPTION"))
        .before_help("Join a team: th login          Start locally: th init ~/my-harness\nSee changes: th status         Get updates:   th sync\nShare work:  th publish        Find code:     th repo search login")
        .disable_help_subcommand(true)
        .subcommand_help_heading("Member commands")
        .arg_required_else_help(true)
        .subcommand_required(true)
        .arg(opt("workspace", "Select an existing workspace by directory").global(true))
        .arg(flag("json", "Write one JSON result and never prompt").global(true))
        .arg(flag("non-interactive", "Never prompt or open a browser").global(true));
    main.subcommands([
        discover,
        secret(),
        run(),
        schedule(),
        job::group(),
        resident::daemon(),
        resident::agent(),
        command(
            "cleanup",
            "Reclaim expired local data, keeping workspaces and pending operations",
        )
        .arg(dry()),
        command("update", "Check and activate a managed client release"),
        check,
        init,
        workspaces,
        login,
        scope(command("whoami", "Check account and effective role")),
        scope(command(
            "logout",
            "End a connection session without removing local files",
        )),
        member(),
        publish(),
        status(),
        diff,
        sync(),
    ])
    .subcommands(resources())
    .subcommand(operator())
    .after_help(concat!(
        "Operator commands:\n  operator  Prepare a team (see th operator --help)\n\n",
        "Discover: th schema --index --json\n",
        "Exit codes: 0 ok, 1 failure, 2 input, 3 access, 4 conflict, 5 pending, 6 partial."
    ))
}
pub fn leaf(mut m: &ArgMatches) -> (String, &ArgMatches) {
    let mut parts = Vec::new();
    while let Some((name, sub)) = m.subcommand() {
        parts.push(name);
        m = sub;
    }
    (parts.join("."), m)
}

pub fn authority(op: &str) -> &'static str {
    match op {
        "operator.bootstrap" => "operator",
        "publish" | "secret.set" | "secret.get" | "secret.delete" | "run" => "editor",
        "member.invite" | "member.invitations" | "member.revoke" | "member.remove"
        | "member.role" => "owner",
        "sync" | "member.list" | "member.leave" | "secret.list" => "member",
        "repo.add" | "repo.ensure" | "repo.sync" => "project",
        "whoami" | "logout" => "connection",
        _ => "local",
    }
}
fn effect(op: &str) -> &'static str {
    match op {
        "job.submit" => {
            "authorize the reviewed job, including any approved provider synchronization"
        }
        "job.cancel" => "request cancellation and preserve prior effects and evidence",
        "job.start" => "release the approved first turn once in the existing Claude session",
        "job.stop" => "request interruption of one active Claude turn and preserve the session",
        "job.correct" => "request one new Claude turn after a verified answer or interruption",
        "daemon.enable" => "start now and at login for this OS user",
        "daemon.disable" => "stop the user service and turn off automatic startup",
        "daemon.start" | "daemon.restart" => {
            "start or restart the user service with the current startup policy"
        }
        "daemon.stop" => "stop scheduled dispatch and agent delivery for this session",
        "agent.handoff" => {
            "prepare one private project, open its exact session, inspect progress or withdraw a prepared link"
        }
        "agent.invite" => {
            "plan or save local invitations and optionally dispatch one question per verified peer"
        }
        "agent.autopilot" => "inspect or update a local run and send approved peer questions",
        "agent.register" => "authorize discovery and automatic turns locally or for one team",
        "agent.unregister" => "withdraw local or team participation",
        "agent.ask" | "agent.tell" | "agent.reply" => {
            "save an exchange and notify the daemon for delivery"
        }
        "agent.cancel" => {
            "withdraw an exchange or a local invitation and its outstanding questions"
        }
        "agent.recover" => {
            "resume the missing invitation step or reconcile an original exchange through the daemon"
        }
        "operator.seed" => "write the workspace template locally",
        "workspace.fill" => "add missing template files locally",
        "operator.bootstrap" => "verify or create a Workspace and print deployment instructions",
        "cleanup" => "inspect or remove expired client-owned files",
        "secret.get" => "reveal one value in a private terminal",
        "secret.set" => "create or replace a variable for the whole team",
        "secret.delete" => "remove a variable for the whole team",
        "run" => "execute a program with the team table filling gaps in the current environment",
        "schedule.add" => "save a disabled local task",
        "schedule.enable" => "save recurring authorization for the user service",
        "schedule.disable" => "revoke recurring approval",
        "schedule.remove" => "retire the local task and grant, keeping shared files",
        "schedule.run" => "execute the approved command once as this user",
        "publish" => "publish selected file versions as one team commit",
        "sync" => "download or adopt a team version",
        "member.invite" | "member.revoke" | "member.remove" | "member.leave" | "member.role" => {
            "change team access"
        }
        "login" | "logout" => "manage a local and remote session",
        "init" => "create or register a workspace",
        "workspace.forget" => {
            "remove one local registration and preserve files, Git history and sessions"
        }
        "repo.ensure" | "repo.sync" => "write a project checkout",
        "repo.add" | "repo.remove" => "edit the local catalog",
        "skill.install" => "create or explicitly replace local user links to workspace Skills",
        "skill.uninstall" => "remove local user links to workspace Skills, keeping their files",
        "update" => "replace the managed client and bundled Skill",
        _ => "inspect",
    }
}
// Never echo an unexpected value, NAME=value or program argument in parser
// diagnostics. Only inspect global options and command names.
pub fn private_input_error(args: &[std::ffi::OsString]) -> Option<Error> {
    let mut words = args.iter().skip(1);
    let mut agent = false;
    while let Some(word) = words.next() {
        let message = match word.to_str()? {
            "--workspace" => {
                words.next()?;
                continue;
            }
            "--non-interactive" | "--json" => continue,
            opt if opt.starts_with("--workspace=") => continue,
            "agent" if !agent => {
                agent = true;
                continue;
            }
            "--quiet" if agent => continue,
            "autopilot" if agent => {
                "Use th agent autopilot with one JSON object on stdin. Check th agent autopilot --help."
            }
            _ if agent => return None,
            "job" => {
                "Use th job --help. Pipe input to th job submit --dry-run, th job submit --review or th job correct. Confirm with the saved review UUID alone."
            }
            "secret" => "Use th secret --help. Enter values privately or use --stdin --apply.",
            "run" => "Use th run [--dry-run] -- PROGRAM [ARGS...]. Place th options before --.",
            _ => return None,
        };
        return Some(Error::input("INVALID_ARGUMENT", message).data(json!({
            "stage":"input","started":false,"next_action":message
        })));
    }
    None
}

// Report only declared flags. Rendered parser errors can contain private user input.
pub fn argument_conflict(error: &clap::Error) -> Error {
    use clap::error::ContextKind::{InvalidArg, PriorArg};
    let root = cli();
    let mut flags = Vec::new();
    for context in [InvalidArg, PriorArg] {
        let Some(value) = error.get(context) else {
            continue;
        };
        for word in value.to_string().split_whitespace() {
            let Some(name) = word.strip_prefix("--") else {
                continue;
            };
            if root
                .get_subcommands()
                .flat_map(|c| std::iter::once(c).chain(c.get_subcommands()))
                .flat_map(Command::get_arguments)
                .any(|arg| arg.get_long() == Some(name))
            {
                flags.push(word.to_owned());
            }
        }
    }
    Error::input("ARGUMENT_CONFLICT", "Choose one of the conflicting options. Check th schema <operation> --json for valid combinations.")
        .data(json!({"conflicts":flags}))
}
pub fn allows_workspace(id: &str) -> bool {
    !id.starts_with("agent.")
        && !id.starts_with("daemon.")
        && !matches!(
            id,
            "init" | "workspace.forget" | "operator.seed" | "operator.bootstrap" | "job.routes"
        )
}

fn resident_scope(id: &str, v: &mut Value) {
    if id.starts_with("agent.") || id.starts_with("daemon.") {
        v["workspace_required"] = json!(false);
        v["scope"] = json!("os_user");
        if id.starts_with("agent.") {
            let arguments = resident::quiet_arguments(id);
            v["quiet"] = json!({"supported":arguments.is_some(),"operation_arguments":arguments,
                "otherwise":QUIET_UNAVAILABLE});
        }
        if id == "agent.handoff" {
            v["terminal_only"] = json!(["open", "retry"]);
            v["team_scope"] =
                json!("Local Claude Code only. No team, ChatGPT or Gemini Desktop authorization.");
            v["unattended_forms"] = json!([
                {"required":["desktop","session","profile","prepare"],"effect":"prepare one new project history link after checking the account"},
                {"required":["desktop","session","verify"],"effect":"inspect the original without sending input"},
                {"required":["desktop","session","profile","release"],"effect":"remove only the verified temporary link after both writers exit"}
            ]);
            return;
        }
        if id == "agent.autopilot" {
            v["team_scope"] = json!(
                "Local registered conversations only. ChatGPT via Codex and Gemini Desktop use the CLI. Claude Desktop Code uses approved project MCP."
            );
            v["stdin"] = json!({"required":true,"max_bytes":pilot::MAX_INPUT,"schema":pilot::input_schema()});
            v["unattended_forms"] = json!([{"required":["stdin"],"effect":effect(id)}]);
            return;
        }
        if id.starts_with("agent.") {
            v["team_scope"] = json!(
                "ChatGPT via Codex and Gemini Desktop support explicit --team on registration, find or send. Claude Desktop Code uses a team alias through approved project MCP. Local list and invite never enroll a team. Existing exchanges retain their original route."
            );
            if !matches!(id, "agent.capabilities" | "agent.probe") {
                v["max_text_bytes"] = json!(th_mailbox::MAX_TEXT);
            }
            if id == "agent.recover" {
                v["terminal_only"] = json!(["retry-stopped"]);
            } else if id == "agent.reply" {
                v["terminal_only"] = json!(["committed-attempt"]);
            }
        }
    }
}

fn forms(c: &Command, id: &str, reviewed: bool, v: &mut Value) {
    if id.starts_with("job.") {
        return job::forms(id, v);
    }
    if reviewed {
        let mut required = vec!["review"];
        match id {
            "member.remove" => required.push("member"),
            "member.revoke" => required.push("invitation"),
            "schedule.run" | "schedule.enable" => required.push("task"),
            _ => (),
        }
        v["unattended_forms"] = json!([{"required":required,"effect":"save review"},{"required":["confirm"],"effect":effect(id)}]);
        if c.get_arguments().any(|a| a.get_id() == "apply") {
            required[0] = "apply";
            let forms = v["unattended_forms"].as_array_mut().unwrap();
            forms.push(json!({"required":required, "effect":effect(id)}));
            if id == "publish" {
                forms.push(json!({"required":["dry-run"],"effect":"inspect without saving"}));
                for form in forms {
                    if form["required"][0] != "confirm" {
                        form["select_one"] = json!(["all", "paths"]);
                    }
                }
            }
        }
    } else if c.get_arguments().any(|a| a.get_id() == "dry-run") {
        v["unattended_forms"] = json!([{"preview":"dry-run","effect":effect(id)}]);
    }
    if matches!(id, "skill.install" | "skill.uninstall") {
        v["unattended_forms"] = json!([{"select_one":["names","all"],"preview":"dry-run"}]);
        if id == "skill.install" {
            v["unattended_forms"][0]["replace-from"] =
                json!("one explicit name and its exact previous link target, never with --all");
        }
    }
    if id.starts_with("secret.") || id == "run" {
        v["workspace_required"] = json!(true);
        v["team_required"] = json!(true);
        match id {
            "secret.set" => {
                v["unattended_forms"] =
                    json!([{"required":["name","stdin","apply"],"effect":effect(id)}]);
            }
            "secret.delete" => {
                v["unattended_forms"] = json!([{"required":["name","apply"],"effect":effect(id)}]);
            }
            "secret.get" => v["unattended_forms"] = json!([]),
            "run" => {
                v["separator"] = json!(
                    "Place all th options before --, followed by the program and its arguments"
                );
                v["unattended_forms"] =
                    json!([{"required":["program"],"preview":"dry-run","effect":effect(id)}]);
                v["exit_status"] = json!(
                    "Returns the child's exit status after launch. With --json before --, only launch metadata is printed."
                );
            }
            _ => {}
        }
    }
    resident_scope(id, v);
    if id.starts_with("schedule.") {
        v["workspace_required"] = json!(true);
        if effect(id) == "inspect" || matches!(id, "schedule.run" | "schedule.enable") {
            v["task_report"] = json!({
                "coverage":"Optional complete or incomplete. Missing means unknown.",
                "verification_required":"Optional boolean. If true, verify effects before continuing. No report authorizes a retry.",
                "with_secrets":"Only the findings count is retained."
            });
        }
        if matches!(id, "schedule.run" | "schedule.enable") {
            v["child_environment"] = json!({
                "TH_RUN_ID":"The run_id recorded before this start",
                "TH_WORKSPACE_ROOT":"Absolute path of the registered checkout",
                "TH_SECRETS_CONTEXT":"Team and account marker when --with-secrets is authorized"
            });
            v["with_secrets"] = json!(
                "Requires team Owner or Editor. Existing task environment values win. Review all team names again after additions, deletions or replacements."
            );
        } else if id == "schedule.add" {
            v["separator"] =
                json!("Place all options before --, followed by the program and its arguments");
        } else if id == "schedule.logs" {
            v["unattended_forms"] = json!([
                {"required":["task"],"effect":"inspect"},
                {"required":["failed"],"effect":"inspect"}
            ]);
        }
    }
}
fn interaction(id: &str) -> &'static str {
    match id {
        "job.submit" => {
            "preview or save one request from stdin. Confirmation can consume model usage and authorizes any reviewed Remote Control sync"
        }
        "job.start" => {
            "requires a connected Claude session waiting under wait_for_start. Uses only the approved input and can consume model usage"
        }
        "job.stop" => "requires an active Claude Remote Control session and the exact turn",
        "job.correct" => {
            "requires the last answered or interrupted turn, an idle Claude session and one JSON object on stdin. A new turn can consume model usage and syncs to the same Anthropic account"
        }
        "agent.status" | "agent.cancel" | "agent.recover" | "agent.unregister" => {
            "verified participant or one attended owner decision"
        }
        "agent.handoff" => {
            "explicit local handoff only. Native Desktop trust and further input stay with the operator"
        }
        "agent.list" | "agent.find" => {
            "local profile inspection. Bound and team scope require a verified desktop conversation"
        }
        "agent.invite" => {
            "verified registered local conversation. Target activation or native approval may be required"
        }
        "agent.autopilot" => {
            "verified local conversation and action-specific authority. Starting requires an approved plan"
        }
        "agent.register" | "agent.ask" | "agent.tell" | "agent.reply" | "agent.inbox"
        | "agent.peer-stdio" => "verified desktop conversation",
        "login" => "browser authorization may be required",
        "skill.install" => "optional terminal selection, explicit names or --all for automation",
        "init" => "may prompt to replace a stale registration in a terminal",
        "secret.set" => {
            "hidden terminal input and confirmation, or --stdin --apply for trusted automation"
        }
        "secret.delete" => "confirm in a terminal or authorize with --apply",
        "secret.list" => {
            "unattended by default. --show requires an Owner or Editor in a private terminal and displays values without prompting"
        }
        "secret.get" => "private terminal required. Displays the value without prompting",
        "schedule.run" | "schedule.enable" | "publish" => {
            "confirm in a terminal, execute with --apply or save and confirm a review"
        }
        "operator.bootstrap" | "member.invite" => "personal terminal required",
        "member.leave" | "member.remove" | "member.revoke" => "explicit confirmation",
        _ => "unattended",
    }
}
fn describe(c: &Command, id: &str, index: bool) -> Value {
    let reviewed = c.get_arguments().any(|arg| arg.get_id() == "review");
    let mut v = json!({"action_kind":if reviewed {"reviewed"}else{"direct"},"id":id,"group":if id.starts_with("operator.") {"operator"} else {"member"},"summary":c.get_about().map(ToString::to_string),"effect":effect(id),"authority":authority(id),
    "interaction":interaction(id)});
    if !index {
        v["output_schema"] = contracts::output_schema(id);
        v["arguments"] = arguments(c, id);
        forms(c, id, reviewed, &mut v);
        v["recovery"] = recovery_guidance(id);
        v["output"] = json!(match id {
            "job.routes" =>
                "Available execution routes and limits in this build. Account eligibility is unchecked.",
            "job.submit" =>
                "Job ID, provider, input digest, state and next action. A saved review includes the exact confirmation command.",
            "job.result" =>
                "Job state, private result when available, usage and separate acceptance state.",
            "job.open" =>
                "Job identity and native guidance. Verification checks the active Claude session or completed Codex history without opening Desktop or taking control.",
            "job.start" =>
                "Job state and first-turn request. Check status for delivery in the original session.",
            "job.stop" =>
                "Job state and interruption request. Check the original turn for a confirmed stop and prior effects.",
            "job.correct" =>
                "Job state and correction request. Check the same session for acceptance and completion of the new turn.",
            "job.status" | "job.cancel" =>
                "Job state, observation time, execution owner, acceptance and next action. A cancellation request alone cannot prove termination.",
            "run" =>
                "team, revision, last access check, names, collisions and launch status. Existing environment values win for collisions, even when empty. No child output in JSON mode.",
            "secret.set" | "secret.delete" =>
                "team, name, action, revision, local refresh status and affected local tasks",
            "secret.list" =>
                "team, role and revision with names or a Viewer declaration report. --show writes all NAME=value pairs to a private terminal only.",
            "secret.get" => "private terminal only. No successful JSON form.",
            "operator.seed" | "workspace.fill" =>
                "path, template, dry_run, created, would_create and preserved paths",
            "cleanup" => "dry_run, candidates, removed, protected items and warnings",
            id if id.starts_with("schedule.") && effect(id) != "inspect" =>
                "review_id and plan for reviewed actions, applied task state, or run_id, outcome and child exit_code",
            "schedule.show" =>
                "launch inputs, approval, dispatch, daemon_ready, next_run_at, last_run and blockers",
            "schedule.logs" =>
                "items with task, run_id, outcome and available report fields, total_items and next_cursor. --failed includes failed and timeout only.",
            "skill.install" | "skill.uninstall" =>
                "dry_run, changed and items with name, source, target, action and any current_source or comparison",
            "skill.list" | "skill.search" =>
                "items with source, entries, target, installed, installation, workspace_source, workspace_link and conflict, plus warnings, total_items and next_cursor",
            "doctor" =>
                "workspace, project_entries, instructions, official_skill, skill_summary, skills, warnings and local tool status. Observed entries do not prove host loading. Each skills[].guide locates SKILL.md. Each skills[].readiness includes static references, tools and an unexecuted check. With --skill, inspect matching sources, schedules and declared team Secrets.",
            "publish" =>
                "selected changes and skill_impact for the proposed tree, a saved review, an unchanged result or a publication receipt. Check th status after interruption.",
            "agent.status" | "agent.cancel" | "agent.recover" =>
                "Exchange receipt or a local invitation summary. Invitations require the original initiating conversation.",
            "agent.peer-stdio" =>
                "MCP stdio. Offers registration, discovery, local invitations, autopilot, ask, status, reply and retirement for a verified local Claude Desktop Code root. Each team requires separate enrollment.",
            "agent.autopilot" =>
                "Run, state, version, goal, criteria, members, remaining sends, effects, events, requests and reviews. A plan also returns the start input to submit unchanged only after approval.",
            "agent.list" | "agent.find" =>
                "items, total_items and next_cursor. Local profiles disclose the desktop, project, responsibility, declared activity and registration time. Host status can be unknown.",
            "agent.invite" =>
                "request_id, stage and separate targets with registration, blocker, request and next action. A saved invitation does not imply delivery.",
            "agent.handoff" =>
                "history, original_verified, desktop_bound, continuation_verified and next_action. A launch request alone proves no takeover.",
            "agent.probe" =>
                "With --conversation, report the visible address match and missing evidence. With --channel-stdio, serve an isolated transport check over MCP. With --bundle, inspect a signed Zed installation. No probe verifies identity or authorizes delivery.",
            "agent.capabilities" =>
                "Build support, desktop interaction, permitted --quiet reads and independent-check providers. With --mcp-stdio, serve only th_capabilities over JSON-RPC. Runtime identity and permission remain unchecked.",
            "status" => "versions, changes, preview, receipt or operation blockers",
            "init" =>
                "path, local_id, mode and created, or a stale registration with forget_args and retry_args",
            "workspace.forget" =>
                "path and forgotten, with the previous local_id and binding when removed",
            "login" | "whoami" => "account, connection and role or required personal step",
            "sync" =>
                "target, adoption and preserved changes. In previews, would_adopt is null until differences are known. Check remote_error before fetching.",
            _ if c.get_arguments().any(|a| a.get_id() == "cursor") =>
                "items, total_items and next_cursor",
            _ => "status and operation data or code, message and data on failure",
        });
    }
    v
}
fn operations(c: &Command, prefix: &str, items: &mut Vec<Value>, index: bool) {
    for child in c
        .get_subcommands()
        .filter(|c| !c.is_hide_set() || c.get_name() == "operator")
    {
        let name = child.get_name();
        let id = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}.{name}")
        };
        if child.has_subcommands() {
            operations(child, &id, items, index);
        } else {
            items.push(describe(child, &id, index));
        }
    }
}
pub fn schema(m: &ArgMatches) -> Result<Value> {
    let id = m
        .get_many::<String>("command")
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(".");
    let mut root = cli();
    root.build();
    let mut rows = Vec::new();
    operations(&root, "", &mut rows, m.get_flag("index"));
    rows.retain(|r| {
        id.is_empty()
            || r["id"] == id
            || r["id"]
                .as_str()
                .is_some_and(|n| n.starts_with(&format!("{id}.")))
    });
    if rows.is_empty() {
        return Err(Error::input("UNKNOWN_OPERATION", "Use th schema --index"));
    }
    Ok(
        json!({"cli_version":VERSION,"schema_version":1,"operations":rows,
 "exit_codes":["ok","error","input_required or invalid_input","access_required","conflict","pending","partial"]}),
    )
}
pub fn known(id: &str) -> bool {
    let mut root = cli();
    root.build();
    let mut cmd = &root;
    for part in id.split('.') {
        let Some(next) = cmd.find_subcommand(part) else {
            return false;
        };
        cmd = next;
    }
    !cmd.has_subcommands() && !cmd.is_hide_set()
}

fn arguments(c: &Command, id: &str) -> Value {
    let args: Vec<_> = c
        .get_arguments()
        .filter(|a| !a.is_hide_set() && (allows_workspace(id) || a.get_id() != "workspace"))
        .collect();
    let conflicts: Vec<_> = args.iter().map(|a| c.get_arg_conflicts_with(a)).collect();
    args.iter().enumerate().map(|(i,a)| {
            let peers:Vec<_>=args.iter().enumerate().filter(|(j,b)| conflicts[i].iter().any(|x| x.get_id()==b.get_id()) || conflicts[*j].iter().any(|x| x.get_id()==a.get_id())).map(|(_,b)|b.get_id().as_str()).collect();
            json!({
                "id": a.get_id().as_str(), "flag": a.get_long(), "short": a.get_short(),
                "required": a.is_required_set(), "takes_value": a.get_action().takes_values(),
                "multiple": a.get_num_args().is_some_and(|n| n.max_values()>1),
                "allowed": a.get_possible_values().iter().map(clap::builder::PossibleValue::get_name).collect::<Vec<_>>(),
                "defaults": a.get_default_values().iter().map(|v| v.to_string_lossy()).collect::<Vec<_>>(),
                "conflicts": peers,
                "description": a.get_help().map(ToString::to_string)
            })
        }).collect()
}

fn recovery_guidance(id: &str) -> Value {
    json!(match id {
        "job.routes" =>
            "Check th job submit --help for input requirements and separate authorization.",
        id if id.starts_with("job.") =>
            "Inspect th job status <job_id> in the same workspace before further action. Never resubmit uncertain work under a new ID.",
        "secret.set" | "secret.delete" =>
            "Check the current team and revision with th sync and th secret list before retrying a write.",
        "run" | "secret.get" | "secret.list" =>
            "Check the registered team and th sync. If a program already started, verify its effects before retrying.",
        id if id.starts_with("daemon.") => "Check th daemon status before changing startup policy.",
        "agent.list" | "agent.find" =>
            "Local inspection needs no registration. Check the original registration for bound and team access.",
        "agent.invite" =>
            "Check th agent status ID before resuming with th agent recover ID. Never create or send again on an uncertain outcome.",
        "agent.autopilot" =>
            "For AUTOPILOT_DIRECT_INPUT_REQUIRED, use a direct request in the registered conversation or have the authorized run owner send a coordinate request to the assigned lead. Check status and prior effects before retrying. Do not replace a stopped run.",
        "agent.handoff" =>
            "Keep the original CLI stopped. Use --verify on the same project and UUID before any further action.",
        "agent.probe" =>
            "Check the selected conversation. A visible address cannot authorize delivery.",
        "agent.capabilities" =>
            "Use th agent register --help for host prerequisites before registering.",
        id if id.starts_with("agent.") =>
            "Inspect the original exchange with th agent status ID. Reconcile uncertain effects before any retry.",
        id if id.starts_with("schedule.") =>
            "Inspect schedule status and logs before retrying. Check changed inputs before authorizing the task again.",
        "skill.install" =>
            "Inspect skill list and conflict items. Review both sources before replacing a known link with --replace-from. Recheck after any failure.",
        "skill.uninstall" =>
            "Check skill list and doctor. Only links to the selected workspace can be removed.",
        "init" =>
            "For STALE_REGISTRATION, verify the target, run forget_args with --json, then retry_args with --json. Never drop the --stale guard.",
        "workspace.forget" =>
            "Check workspace list. Run init on a preserved root to register it again. Stop if the local ID or directory changed.",
        "publish" => "Run th status to check the original request before retrying.",
        "sync" => "Inspect status and resume from the last verified state in the same workspace.",
        "member.invite" | "member.revoke" =>
            "Verify member invitations before trying another write.",
        "member.leave" | "member.role" | "member.remove" =>
            "Read back membership before another change.",
        "operator.bootstrap" =>
            "Repeat the same command in the original home to check the saved Workspace ID before retrying creation.",
        "login" => "Use a personal terminal for authorization. Check whoami before retrying.",
        "update" => "Check the active version before trying the official installer.",
        _ => "Check the target, inputs and reported blockers before retrying.",
    })
}
