use super::{Command, arg, command, opt, paged, scope};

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
    command("agent","Connect participating Codex conversations on this computer or in a selected team")
        .before_help("Find a peer: th agent find identity\nAsk a question: th agent ask PEER_ID \"What changed?\"\nCheck progress: th agent status REQUEST_ID")
        .after_help("Registering permits automatic turns and may consume model usage. Register separately for each team. Peers retain their own permissions. A stopped daemon keeps durable work pending.")
        .subcommand_required(true)
        .subcommands([
            scope(command("register","Allow local wake-up of this conversation or add it to one team. Automatic turns use your Codex account"))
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
            command("status","Inspect a saved exchange, current input and any paused delivery").arg(id()),
            command("cancel","Withdraw a request while retaining evidence of earlier effects").arg(id()),
            command("recover","Reconcile a missing step on the original route without clearing a stop").arg(id())
                .arg(opt("retry-stopped","Stopped attempt ID. Requires verified no-effect evidence and one-time approval in a personal terminal")),
        ])
}
