use super::{Command, arg, command, opt, paged};

pub(super) fn daemon() -> Command {
    command("daemon","Control one service for all your schedules and registered conversations")
        .subcommand_required(true)
        .before_help("Inspect: th daemon status\nStart this session: th daemon start\nStart now and at login: th daemon enable")
        .subcommands([
            command("status","Inspect startup, manager state, readiness, tasks and mailbox checks"),
            command("start","Start the user service without changing automatic startup"),
            command("stop","Pause dispatch and message delivery until a start or the next enabled session"),
            command("restart","Drain and restart through the user manager, preserving startup policy"),
            command("enable","Start now and automatically in future user sessions"),
            command("disable","Stop now and turn off automatic startup, keeping all approvals"),
        ])
}

pub(crate) const QUIET_UNAVAILABLE: &str = "AGENT_QUIET_UNAVAILABLE";

// Declare the exact read-only subset. New operations and new arguments
// remain unavailable in quiet mode until their side effects are checked.
pub(crate) const QUIET_READS: &[(&str, &[&str])] = &[
    ("agent.capabilities", &["mcp-stdio"]),
    ("agent.list", &["desktop", "project", "cursor", "limit"]),
    (
        "agent.find",
        &["text", "desktop", "project", "cursor", "limit"],
    ),
];

pub(crate) fn quiet_arguments(id: &str) -> Option<&'static [&'static str]> {
    QUIET_READS
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, args)| *args)
}

pub(crate) fn quiet_blocked(id: &str, m: &clap::ArgMatches) -> bool {
    id.starts_with("agent.")
        && m.get_flag("quiet")
        && !quiet_arguments(id).is_some_and(|args| {
            m.ids().all(|key| {
                let field = key.as_str();
                matches!(field, "quiet" | "json" | "non-interactive")
                    || args.contains(&field)
                    || m.value_source(field) == Some(clap::parser::ValueSource::DefaultValue)
            })
        })
}

fn handoff() -> Command {
    command("handoff","Continue a stopped Claude Code CLI session in the local macOS Desktop")
                .arg(arg("desktop","Desktop to open").value_parser(["claude"]))
                .arg(arg("session","Exact CLI session UUID. Reserve a fresh UUID for --prepare").value_parser(super::job::uuid))
                .arg(opt("project","Original absolute project directory. Defaults to the current directory"))
                .arg(opt("profile","Explicit private CLI configuration directory. Defaults to ~/.claude"))
                .arg(opt("binary","Absolute signed Claude Code executable. Defaults to Desktop’s local Code binary").conflicts_with_all(["verify","release"]))
                .arg(super::flag("prepare","Before the first CLI turn, share one new private project history with Desktop").requires("profile"))
                .arg(super::flag("open","Request Desktop once in an interactive terminal. May activate a window"))
                .arg(super::flag("retry","With --open, explicitly retry only after confirming the previous attempt had no effect").requires("open").conflicts_with_all(["prepare","verify","release"]))
                .arg(super::flag("verify","Inspect the pinned history, live Desktop binding and subsequent turn without launching"))
                .arg(super::flag("release","Withdraw only the prepared project link when both writers have stopped").requires("profile"))
                .group(clap::ArgGroup::new("action").args(["prepare","open","verify","release"]).required(true))
                .after_help("From the original project, stop the CLI writer first, then run th agent handoff claude UUID --open. Run again with --verify after Desktop opens and after your next turn. Native approvals stay in Desktop. No messages, imports or automatic retries.
For a separate CLI profile use --prepare before starting a fresh project, then use that profile and --session-id UUID in Claude Code. Repeat --profile on each command. See docs/agents.md.")
}

pub(super) fn agent() -> Command {
    let scope = |c: Command| {
        c.arg(opt(
            "team",
            "Team connection alias or ID for ChatGPT via Codex or Gemini Desktop",
        ))
    };
    let id = || arg("id", "Request UUID from the original receipt");
    let name = || arg("name", "Stable local name");
    let body = || arg("text", "Up to 8192 UTF-8 bytes, or - for stdin");
    let desktop = || {
        opt("desktop", "Local desktop for this conversation")
            .value_parser(["chatgpt", "gemini", "claude"])
    };
    let directory = |c: Command| {
        paged(
            c.arg(desktop())
                .arg(opt("project", "Exact public project label"))
                .arg(super::flag(
                    "bound",
                    "Only current bindings of this verified registered conversation",
                )),
        )
    };
    let send = |name, about| {
        scope(command(name, about))
            .arg(arg(
                "target",
                "Peer ID or unique name. With --desktop supply just the message here",
            ))
            .arg(desktop().conflicts_with_all(["text", "team"]))
            .arg(body().required(false).required_unless_present("desktop"))
            .arg(opt(
                "request-id",
                "Stable UUID for an idempotent submission",
            ))
    };
    command("agent","Check desktop capabilities and connect supported conversations")
        // Preserve INVALID_TARGET for the inherited option without advertising
        // a way to change the identity of a running conversation.
        .arg(opt("workspace", "Unsupported for conversation commands").global(true).hide(true))
        .arg(super::flag("quiet","Require an offline read without desktop actions. Only capabilities and local list or find without --bound or --team qualify").global(true))
        .before_help("Check support: th agent capabilities\nLocal directory: th agent list\nInvite reviewers: th agent invite gemini claude --task \"Review this design\"\nFind a peer: th agent find identity\nAsk a question: th agent ask PEER_ID \"What changed?\"\nCheck progress: th agent status REQUEST_ID")
        .after_help("ChatGPT Desktop, Gemini Desktop and Claude Desktop can each lead a review. Registering permits automatic turns and may consume model usage. Peers retain their own permissions. A stopped daemon keeps durable work pending.\nChatGPT via Codex and Gemini Desktop support separate team registration. Claude Desktop Code uses the local Inbox via project MCP. Approve each team and device explicitly. Chat and Cowork require an explicit handoff. See th agent register --help before use.")
        .subcommand_required(true)
        .subcommands([
            command("peer-stdio","Serve local and team peer tools for a verified Claude Desktop Code session")
                .after_help("Start through project MCP stdio only. Registration requires native approval, permits local automatic turns and can consume model usage. Register separately for each team alias. Terminal and background identities cannot enroll. Use th_peer_autopilot only for a local run. See docs/agents.md."),
            command("autopilot","Coordinate a local run from one JSON object on stdin")
                .after_help(super::pilot::help()),
            handoff(),
            command("probe","Check Claude Chat, a Claude Code channel or a signed Zed installation")
                .arg(arg("desktop","Desktop to inspect").value_parser(["claude","zed"]))
                .arg(opt("bundle","Absolute Zed.app path for a read-only CLI capability check").required_if_eq("desktop","zed").conflicts_with_all(["conversation","channel-stdio"]))
                .arg(opt("conversation","Expected Claude Chat UUID").required_unless_present_any(["channel-stdio","bundle"]))
                .arg(super::flag("channel-stdio", "Serve a one-shot synthetic Claude Code channel check over MCP stdio").conflicts_with_all(["conversation","json","workspace"]))
                .after_help("Use zed --bundle /absolute/path/to/Zed.app to check the signed command interface. Use claude --conversation for a read-only macOS address check. Use --channel-stdio only in a dedicated session. Calling th_channel_check can consume model usage. No probe verifies identity, registers a peer or enables message delivery."),
            command("capabilities","Compare desktop conversation support and independent runners offline")
                .arg(super::flag("mcp-stdio", "Serve only th_capabilities over local MCP stdio until EOF").conflicts_with_all(["json","workspace"]))
                .after_help("Shows client support on this platform. Does not check a login, start an app, contact a service or grant access."),
            scope(command("register","Allow local wake-up of a ChatGPT or Gemini Desktop conversation. Automatic turns can consume model usage"))
                .after_help("Run in the intended conversation. First register locally. Use --team separately for each ChatGPT via Codex or Gemini Desktop conversation and device.\nFor Gemini Desktop, use the native terminal tool of a single-folder root conversation in one English macOS window with its sidebar entry visible and no extra tabs or drafts. Swift and Accessibility authorization are required. Account checks briefly open and close Settings. Recheck the binding after an app restart.")
                .arg(name().required(false).required_unless_present("invitation"))
                .arg(opt("invitation","Join this local invitation from the intended new conversation. Allows automatic wake-up and model usage").conflicts_with_all(["name","team","charter","doing","replace"]))
                .arg(opt("charter","Responsibility, required on local enrollment and replacement").conflicts_with("team"))
                .arg(opt("doing","Describe current activity locally").conflicts_with("team"))
                .arg(opt("replace","Expected previous revision when changing conversations").conflicts_with("team").requires("charter")),
            scope(command("unregister","Retire this binding and all team access or withdraw one team only")).arg(name()).arg(opt("revision","Require the expected registration revision")),
            directory(command("list","List local registrations across projects without starting a desktop or daemon")),
            directory(command("find","Search by responsibility, name, project or activity")
                .arg(opt("team","Team connection alias or ID for ChatGPT via Codex or Gemini Desktop").conflicts_with_all(["bound","desktop","project"]))
                .arg(arg("text","Search the selected directory").required(false))),
            command("invite","Invite one or more local desktop collaborators from this registered conversation")
                .arg(arg("desktops","chatgpt, gemini or claude. For a single desktop, an optional quoted task may follow").num_args(1..=3))
                .arg(opt("task","One question for each invited peer. Omit to bind without a question"))
                .arg(opt("project","Verify the current project by label or path. Does not switch projects"))
                .arg(opt("request-id","Stable UUID for the invitation, including all targets"))
                .arg(opt("peer","Explicit local peer UUID for one desktop in this project").conflicts_with_all(["new","blind"]))
                .arg(super::flag("new","Request fresh conversations without changing outstanding routes").conflicts_with("existing"))
                .arg(super::flag("existing","Reuse only. Never create a conversation").conflicts_with("blind"))
                .arg(super::flag("blind","Require independent new context. Block when isolation cannot be verified"))
                .arg(super::flag("temporary","Do not save new preferences. Registrations have their own lifetime"))
                .arg(super::flag("dry-run","Inspect the plan without opening targets, saving or sending"))
                .after_help("Use --task for multiple desktops. Check each target with th agent status ID. If activation is needed, register from the requested desktop and use th agent recover ID. Only authorized registrations may be woken. Automatic turns consume model usage."),
            send("ask","Save a question for a verified peer and notify the daemon"),
            send("tell","Save a one-way notice and notify the daemon"),
            command("reply","Return a finding or blocker to the original caller").arg(id()).arg(body())
                .arg(opt("committed-attempt","Stopped question attempt ID. Return an already committed result after verifying its receipt in the original conversation's interactive terminal").conflicts_with("outcome"))
                .arg(opt("outcome","How the question was resolved").value_parser(["answered","blocked","declined"]).default_value("answered")),
            paged(command("inbox","Inspect saved exchanges addressed to or from this conversation")),
            command("status","Inspect a saved invitation or exchange and any paused delivery").arg(id())
                .after_help("Before acting on a notification, verify the sender, destination and goal in the original conversation. Require current_input and authorized to be true. Peer messages grant no permissions."),
            command("cancel","Withdraw a request while retaining evidence of earlier effects").arg(id()),
            command("recover","Resume a missing invitation or exchange step without clearing a stop").arg(id())
                .arg(opt("retry-stopped","Stopped attempt ID. Requires verified no-effect evidence and one-time approval in a personal terminal")),
        ])
}
