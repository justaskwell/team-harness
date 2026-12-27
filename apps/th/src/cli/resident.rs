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
    let send = |name, about| {
        scope(command(name, about))
            .arg(arg("target", "Peer ID or unique name in this scope"))
            .arg(body())
            .arg(opt(
                "request-id",
                "Stable UUID for an idempotent submission",
            ))
    };
    command("agent","Check desktop capabilities and connect supported conversations")
        // Preserve INVALID_TARGET for the inherited option without advertising
        // a way to change the identity of a running conversation.
        .arg(opt("workspace", "Unsupported for conversation commands").global(true).hide(true))
        .before_help("Check support: th agent capabilities\nFind a peer: th agent find identity\nAsk a question: th agent ask PEER_ID \"What changed?\"\nCheck progress: th agent status REQUEST_ID")
        .after_help("ChatGPT Desktop, Gemini Desktop and Claude Desktop can each lead a review. Registering permits automatic turns and may consume model usage. Peers retain their own permissions. A stopped daemon keeps durable work pending.\nChatGPT via Codex and Gemini Desktop support separate team registration. Claude Desktop Code uses the local Inbox via project MCP. Approve each team and device explicitly. Chat and Cowork require an explicit handoff. See th agent register --help before use.")
        .subcommand_required(true)
        .subcommands([
            command("peer-stdio","Serve local and team peer tools for a verified Claude Desktop Code session")
                .after_help("Start through project MCP stdio only. Registration requires native approval, permits local automatic turns and can consume model usage. Register separately for each team alias. Terminal and background identities cannot enroll. See docs/agents.md."),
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
                .arg(name()).arg(opt("charter","Responsibility, required on local enrollment and replacement").conflicts_with("team"))
                .arg(opt("doing","Describe current activity locally").conflicts_with("team"))
                .arg(opt("replace","Expected previous revision when changing conversations").conflicts_with("team").requires("charter")),
            scope(command("unregister","Retire this binding and all team access or withdraw one team only")).arg(name()).arg(opt("revision","Require the expected registration revision")),
            paged(scope(command("find","Browse or search by responsibility, name, project or activity")).arg(arg("text","Search the selected directory").required(false))),
            send("ask","Save a question for a verified peer and notify the daemon"),
            send("tell","Save a one-way notice and notify the daemon"),
            command("reply","Return a finding or blocker to the original caller").arg(id()).arg(body())
                .arg(opt("committed-attempt","Stopped question attempt ID. Return an already committed result after verifying its receipt in the original conversation's interactive terminal").conflicts_with("outcome"))
                .arg(opt("outcome","How the question was resolved").value_parser(["answered","blocked","declined"]).default_value("answered")),
            paged(command("inbox","Inspect saved exchanges addressed to or from this conversation")),
            command("status","Inspect a saved exchange, current input and any paused delivery").arg(id())
                .after_help("Before acting on a notification, verify the sender, destination and goal in the original conversation. Require current_input and authorized to be true. Peer messages grant no permissions."),
            command("cancel","Withdraw a request while retaining evidence of earlier effects").arg(id()),
            command("recover","Reconcile a missing step on the original route without clearing a stop").arg(id())
                .arg(opt("retry-stopped","Stopped attempt ID. Requires verified no-effect evidence and one-time approval in a personal terminal")),
        ])
}
