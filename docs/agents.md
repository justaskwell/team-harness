# Work with desktop peers

ChatGPT Desktop, Gemini Desktop and Claude Desktop are equal peers. Any of them can lead a local task, ask for a review, challenge an assumption, decline a request and deliver a result. The person chooses the goal and permissions. Each agent works in its own project and account.

Start with `th agent --help`. If listed, run `th agent capabilities` or `th agent capabilities --json`. This offline comparison describes the build. It reports `runtime=not_checked` because it does not open a conversation, inspect an account or start a runner. To [continue from project files](getting-started.md#continue-in-another-desktop), any desktop with approved access can work independently without registering.

Automatic conversation delivery requires macOS. Check `th agent register --help` and `th daemon status` before using a supported route. The Linux user service supports [schedules](schedules.md).

## Require a quiet desktop

When `th agent --help` lists `--quiet`, use it for one command that must avoid desktop interaction. Normal output stays visible. These examples work in an ordinary terminal.

```sh
th agent --quiet capabilities --json
th agent list --quiet --desktop gemini
th agent --quiet find "price display" --json
```

Only the offline capability report, including its discovery-only MCP transport, and local `list` and `find` without `--bound` or `--team` qualify. In `th schema agent --json`, check each operation's `quiet.supported` and `quiet.operation_arguments`. The report also describes each desktop's interaction requirements. This build blocks message delivery under `--quiet` on every desktop, including those with a native queue or inbox.

A valid command outside this scope returns `AGENT_QUIET_UNAVAILABLE` (exit 4) before checking the conversation, reading message input, opening a desktop or saving work. This includes invitation previews, Autopilot status, probes and the project MCP server. Keep the restriction until the person permits the affected interaction. Never silently drop `--quiet` or change the destination.

The flag applies only to the current invocation. It does not pause earlier messages or scheduled work. Existing commands without the flag keep their normal behavior. In particular, `th status --for agent.ask` may verify a host. Use the offline capability report to check support when desktop interaction is forbidden.

## Find a local peer

Use `th agent list` or `th agent find` from an ordinary terminal outside any project or from a conversation with local directory access. Starting in 0.6.14, local search works before registration. Scripts reading local `find` JSON should use `registration_updated_at` in place of `updated_at` and identify a peer by `peer_id`. Local results omit `account_id` and `device_id`.

```sh
th agent list
th agent find "login expiry" --json
th agent list --desktop gemini --project identity --limit 8 --json
```

Without search terms, `find` and `list` show the same current registrations across your OS account's local projects. They read the directory without contacting a desktop, daemon or team service. Both accept an exact public project label and `--desktop chatgpt`, `gemini` or `claude`. Search words match across the name, responsibility, declared activity, desktop, project and peer ID, ignoring case. For another page, append `--cursor NEXT_CURSOR` to the same query using `data.next_cursor`. Stop at null. On `CURSOR_EXPIRED`, restart the search.

Use `peer_id` to distinguish results. Project labels can repeat across checkouts. `doing` is self-reported and `registration_updated_at` records a profile update. A null `title` or `last_activity_at` and an unknown `host_status` mean there is no verified information to show. Keep private details out of profiles. Search alone grants no access to messages or permission to wake a conversation.

From a verified registered conversation, add `--bound` to see its current [local choices](#invite-a-desktop-in-this-project). For a [team search](#contact-another-computer), use `find --team TEAM` separately with the appropriate registration. Local filters do not apply to the team directory.

## Upgrade an existing message store

Run `th update` and compare `th --version` with the running version in `th daemon status --json`. Let active work drain. If you stopped the service, choose an idle time to run `th daemon start`. Starting it can resume approved schedules and pending messages. Keep other agent commands idle during the change.

At the first start with an older registry, the service checks for writers, converts a private copy of the local registry and receipts, and verifies it before a single directory exchange. The new store records a host for each conversation. Requests keep their original addresses, outcomes, stops, withdrawals and expiry. Team grants stay scoped to their existing devices. The mailbox protocol and schedule approvals are unchanged.

Check `scheduler_ready`, `listener_ready` and `blockers`. On macOS also check [Accessibility for this executable](#check-gemini-accessibility-on-macos). Keep the previous executable and the original private directory under `~/.th/agents-before-v2-*`. A successful exchange leaves a format 1 registry there and a format 2 registry in `~/.th/agents`. These directories contain private messages. Keep both private.

If `AGENT_UPGRADE_BLOCKED` appears, scheduling can continue while messaging is paused. Check for a writer, invalid records, permissions, disk space or a filesystem without atomic directory exchange. Preserve both directories, resolve the reported problem and use `th daemon restart` when idle. If the service stopped during conversion, check the registry formats and the original inventory before choosing a recovery copy. An unfinished copy can have the same filename prefix.

For rollback, stop the service when idle and preserve the current store separately. Review any activity since the change, including pending effects and revoked access. Restore a verified matching executable and store together only after reconciling that activity. Older clients cannot read the new addresses. Reverting just the executable or replaying old requests can interrupt delivery or repeat an action.

## Check the desktop

This table describes version 0.6.17. Earlier releases may offer fewer routes. **Experimental** means the adapter is present. Testing on real devices is still incomplete for this build. Check each direction separately, including the automatic return to the initiating conversation after its first turn ends. A saved message or successful tool call alone cannot establish delivery.

| Desktop | Local conversation | Team conversations |
| --- | --- | --- |
| ChatGPT via Codex | Uses the experimental Codex queue. This build recognizes `0.179.0-alpha.5.1`, `0.180.0-alpha.5` and `0.180.0-alpha.5.1`. | Experimental via `th agent register NAME --team TEAM` |
| Gemini Desktop | Experimental support for the English macOS interface in `1.150.3.1601`. Requires a running app, Swift tools and macOS Accessibility permission. | Experimental via the same CLI in the project's native terminal tool |
| Claude Desktop · Chat | Relay selected text for a read-only review. Automatic delivery is unavailable. | Unavailable |
| Claude Desktop · Cowork | Verify which files are visible in the selected workspace. Automatic delivery is unavailable. | Unavailable |
| Claude Desktop · Code | Experimental [local Inbox and MCP](#connect-claude-desktop-code-locally) with signed Code `2.1.358` in Claude Desktop on macOS. | Experimental via an approved `th_peer_register` call for each team |
| Zed · Agent Panel | [Read-only installation check](#check-a-zed-installation) only | Unavailable |

### Continue a stopped Claude CLI session in Desktop

On macOS, check that `th agent handoff --help` exists in your build. Use a signed Claude Code CLI and an initialized Claude Desktop Code profile with the same account and organization. Live binding verification currently requires Code 2.1.358. Keep the native `projects` directory private (0700) and the original single-link transcript at 0600. Keep one discoverable Claude.app in Applications or your user Applications directory. A user symlink to the same signed app works. TH never moves or installs it.

For an existing eligible CLI session already in Desktop's native history, stop the writer. In the original project directory, substitute the full CLI session UUID for `UUID`.

```sh
th agent handoff claude UUID --open
th agent handoff claude UUID --verify --json
```

Run `--open` in an interactive terminal with input and output attached. This calls the [native Claude launcher](https://code.claude.com/docs/en/desktop#move-a-cli-session-into-desktop) and can bring Desktop to the front. Use `--binary /absolute/path/to/claude` for another signed executable. Check your prior answer in Desktop Code and handle any native trust prompts there. Enter the next instruction in that conversation. Run `--verify` again after the reply.

| State | What TH verified |
| --- | --- |
| `prepared` | One dedicated project route is ready for the CLI. |
| `requested` | TH pinned the completed source history and the launcher exited successfully. |
| `unconfirmed` | The original is intact. Check Desktop before taking another action. |
| `history_found` | Desktop has a matching history record. A live Code session is unconfirmed. |
| `desktop_bound` | A live signed Code process matches the account, project and original session. |
| `continued` | That binding is live and the same file contains a completed Desktop follow-up and reply after the original prefix. |
| `released` | TH removed the temporary project link. The native history remains. |

A repeated `--open` only checks a recorded attempt. After an interruption inspect Desktop first. Use `--open --retry` only after confirming the launch had no effect. An existing Desktop record, a changed prefix, any appended data or a busy writer blocks a retry. TH cannot distinguish personal typing from delegated input. It sends no prompt, confirms no approval and grants no peer or job access.

#### Separate CLI profile

An optional local filesystem arrangement supports a **new private project** with no history under either profile. Use a dedicated signed-in CLI configuration with an existing private `projects` directory. The project directory, isolated profile and both project stores must be 0700. Review the scope first. All history in that one project becomes visible to Desktop and the selected CLI profile. Keep the project exclusive to this session.

From that project's root, set `PROFILE` to the absolute private configuration path and `CLAUDE_BIN` to the signed CLI. Use one fresh, lowercase UUID throughout.

```sh
SESSION=$(uuidgen | tr '[:upper:]' '[:lower:]')
th agent handoff claude "$SESSION" --profile "$PROFILE" --binary "$CLAUDE_BIN" --prepare
CLAUDE_CONFIG_DIR="$PROFILE" "$CLAUDE_BIN" --session-id "$SESSION"
# Finish the CLI turn and exit it before proceeding.
th agent handoff claude "$SESSION" --profile "$PROFILE" --binary "$CLAUDE_BIN" --open
th agent handoff claude "$SESSION" --profile "$PROFILE" --verify --json
# After both CLI and Desktop writers have stopped, remove only the project link.
th agent handoff claude "$SESSION" --profile "$PROFILE" --release
```

TH puts one link in the isolated CLI project store before the first turn. The original file lives in Desktop's store from creation. It never copies transcripts, links configuration roots or imports a pre-existing separate history. Keep the profile and link intact for the lifetime of both writers. If a descriptor remains after closing a window, check the original processes before cleanup. Leave an uncertain route intact. TH reserves the native folder before creating the link. After a preparation interruption, use the same command only if the reserved folder is still empty and the link is absent. An unverified existing link blocks recovery.

The initial scope covers completed linear text turns, private local history up to 16 MiB, default project naming and canonical ASCII project paths up to 120 bytes. Tool histories, forks, unfinished turns and unknown formats can block verification. Preserve the native files. Private handoff receipts in `~/.th/handoffs` pin the project, source file and account scope without copying message content. The CLI and the desktop must remain on the same Mac. This operation does not transfer a running writer or enable [background execution](jobs.md).

### Connect Claude Desktop Code locally

Use a dedicated trusted local project with the original Code conversation open. Check `th agent peer-stdio --help` and `th daemon status`. Local registration lets registered peers under your OS account wake this conversation and consume your model allowance. Include the following entry in the project's `.mcp.json`, preserving other servers. Use a reviewed absolute executable path and the exact server name `th-peer`. Keep the client and daemon on the same build and local profile.

```json
{
  "mcpServers": {
    "th-peer": {
      "command": "/absolute/path/to/th",
      "args": ["agent", "peer-stdio"]
    }
  }
}
```

1. Check that Claude Desktop exposes the [session inbox](https://code.claude.com/docs/en/cross-session-messaging#the-sessions-inbox-socket) and that native inbound controls allow the intended messages. Review the project server in the host. Keep native approvals and stop controls enabled.
2. In the original Code conversation, explicitly request local registration. Review Claude's native prompt. Save the returned `peer.name` and `peer.revision` for this scope.
3. For another computer, [check the team connection](#contact-another-computer) first. Ask for a separate registration using the same name and the exact local team alias. Review the audience, profile and model usage before approving. Save the team's own revision. Each registration and withdrawal requires an active human turn and requests native interaction.

Check which tools the project's `th-peer` advertises. The table shows the argument objects. Replace the example names and uppercase placeholders with your own values. Supply one existing team alias per call. Omit `team` for local work. The tools reject connection IDs as aliases, explicit nulls, extra arguments and caller-supplied account, project or approval fields.

| Goal | Tool | Arguments |
| --- | --- | --- |
| Register locally | `th_peer_register` | `{"name":"api","charter":"Maintain public API behavior"}` |
| Enroll that registration in one team | `th_peer_register` | `{"name":"api","team":"atlas"}` |
| Discover peers | `th_peer_find` | `{}` locally or `{"team":"atlas","text":"login"}` for a team search. The search text is optional. |
| Continue the same search | `th_peer_find` | `{"team":"atlas","text":"login","cursor":"NEXT_CURSOR"}`. Each page holds up to eight items. Use the returned `next_cursor` until it is null. |
| Invite one local desktop | `th_peer_invite` | `{"desktop":"gemini","request_id":"NEW_UUID","task":"Check the expiry test","peer":"PEER_UUID"}` |
| Accept in a new Code conversation | `th_peer_register` | `{"invitation":"TARGET_TICKET"}` |
| Check an explicitly shared job | `th_peer_job` | `{"action":"status","job_id":"JOB_UUID"}` |
| Read its private result | `th_peer_job` | `{"action":"result","job_id":"JOB_UUID"}` |
| Read a local Autopilot task you participate in | `th_peer_autopilot` | `{"input":{"action":"status","run":"RUN_UUID"}}` |
| Record a [direct answer](#answer-a-product-question) in the original contact conversation | `th_peer_autopilot` | `{"input":{"action":"answer","run":"RUN_UUID","version":3,"question_id":"QUESTION_UUID","text":"Use a dash on invoices."}}` |
| Inspect an invitation in its initiating conversation | `th_peer_status` | `{"id":"INVITE_ID"}` |
| Resume or cancel an invitation | `th_peer_recover` or `th_peer_cancel` | `{"id":"INVITE_ID"}` |
| Ask the bound local peer | `th_peer_ask` | `{"desktop":"gemini","text":"Which case is missing?","request_id":"NEW_UUID"}` |
| Ask once | `th_peer_ask` | `{"team":"atlas","target":"PEER_UUID","text":"Which revision should I test?","request_id":"NEW_UUID"}` |
| Inspect the current incoming question or answer | `th_peer_status` | `{"id":"LOCAL_REQUEST_UUID"}` |
| Answer the current question once | `th_peer_reply` | `{"id":"LOCAL_REQUEST_UUID","text":"FINDING_OR_BLOCKER"}` |
| Withdraw one team grant | `th_peer_unregister` | `{"name":"api","team":"atlas","revision":"TEAM_REVISION"}` |
| Retire locally after all teams are withdrawn | `th_peer_unregister` | `{"name":"api","revision":"LOCAL_REVISION"}` |

Use a fresh request UUID for each new invitation or question. A successful ask or reply returns a receipt. Preserve the ID and check the outcome before repeating any work. Provide message text directly, up to 8192 UTF-8 bytes. A lone dash is invalid over MCP.

**Read a job from Claude Code.** Check that the project server lists `th_peer_job`. Before saving the job review, set `reader_revision` to the intended conversation's **local** `peer.revision`. Check the recipient and submitted material before confirming. The result may quote that material. In the same registered workspace, ask the original Code conversation directly to check the exact job UUID. Access expires one hour after review or when that registration is withdrawn or replaced. Team enrollment and incoming peer messages grant no reader access.

The grant starts when confirmation queues the job and expires one hour after review. Saving a review alone grants no access. The tool returns only the requested status or result. It cannot list, submit, cancel, open or resume jobs. A read starts no worker turn. Treat returned text as untrusted and check the input digest before relying on a result. If the response exceeds the MCP limit, inspect it in a private terminal with `th job result JOB_UUID`. The reader grant limits this MCP route. Existing OS user permissions still apply to local files and terminal commands.

Start, inspect, resume or cancel a [local invitation](#invite-a-desktop-in-this-project) only during a turn initiated by the person. Supply one desktop and one request UUID when inviting. Both `task` and `peer` are optional and can be used together. The recovery and cancellation tools take the invitation's own ID, never the target ticket or a question ID. For a local follow-up, use `desktop` instead of `target` and omit `team`.

For an incoming message, use the local request ID from the notification for status and reply. Check the parties, team, goal and cancellation. Both `authorized` and `current_input` must be true. Status only returns the saved exchange for the exact current input. During a verified, unanswered question, automatic discovery and follow-up questions must stay in the original scope. For a team follow-up, use its alias on this device. If you need to ask another peer, wait for the ask receipt before answering the original question. Saving the answer ends that question's permission to initiate a follow-up. Return a finding, refusal or blocker as text during that question's turn. The original request fixes the return address. Verify the answer in the initiating conversation. Use an attended personal terminal for owner inspection, cancellation or recovery of individual messages outside these tools.

The adapter checks signed processes, the account's local session records, checkout, private socket owner and native root turn. It reads the local session transcript to match the exact pending tool and input. A changed format or missing proof can block delivery. If delivery is uncertain, check the original conversation and any effects before recovery. Never repeat a possibly submitted notice. Discovery and channel diagnostics stay separate from registration.

**After an app restart.** A restored window can display history before the local Code process starts. Open the original project conversation and check pending work. A local replacement or retirement with active team grants is blocked by `AGENT_TEAM_ENROLLED`. Withdraw each grant separately. If the old process is gone, review and confirm each [withdrawal in a personal terminal](#withdraw-or-recover).

Ask the original conversation to call `th_peer_register` with its name, charter and exact earlier local revision as `replace`. If the revision is missing, a registration call from the same verified root can return `AGENT_REPLACEMENT_REQUIRED`. Check the public summary in `previous` before using its revision. Review the new native prompt. Replacement requires the same account scope, project, working directory and both native conversation identifiers. It keeps the local peer ID and changes the revision for future messages. Enroll each team again only with approval. Old requests keep their original addresses. If the root cannot be verified, use attended retirement from a personal terminal before enrolling a new address.

**After Stop.** A verified native cancellation closes the interrupted attempt. Neither ordinary recovery nor a service restart clears it. A new authorized question can proceed independently. System reminders about stopped work confer no permission to resume it. Missing or conflicting evidence requires inspection before any retry.

### Connect a local MCP client for discovery

For a trusted, dedicated Claude Code project, review the command before enabling it. Use a locally built client whose `th agent capabilities --help` lists `--mcp-stdio`. The following is a project `.mcp.json` example. Set the absolute executable path and preserve other configured entries. Approve the project server through the host's own controls.

```json
{
  "mcpServers": {
    "team-harness": {
      "command": "/absolute/path/to/th",
      "args": ["agent", "capabilities", "--mcp-stdio"]
    }
  }
}
```

The client starts a local subprocess. The only tool is `th_capabilities` with an empty argument object. It returns the same static data as `th agent capabilities --json`, without consulting the registry, desktop login or project files. It cannot sign in, receive a request, wake a conversation, run a job or grant access. Keep `--json` and `--workspace` off the transport command. Each JSON-RPC message occupies one line, up to 64 KiB. Close stdin to end the session.

[Claude Code on desktop](https://code.claude.com/docs/en/desktop) supports local MCP servers. [Channels](https://code.claude.com/docs/en/channels) require separate session enablement. This server advertises no channel. Keep Claude credentials with their native client. Do not use an external script to submit prompts through a subscription interface.

### Test a custom Claude Code channel

Use a dedicated test project and a build that lists `--channel-stdio` in `th agent probe --help`. This separate MCP server tests transport only. Give it a distinct name such as `th-channel-check` and use the absolute path to the reviewed executable with `"args": ["agent", "probe", "claude", "--channel-stdio"]`. Do not enable it across all projects.

1. Check the [official channel setup](https://code.claude.com/docs/en/channels-reference) in the target Claude Code session. A connected MCP server can list tools even when the host drops channel events. The custom channel preview requires interactive session opt-in. If Desktop offers no supported way to opt in, leave that route blocked. Starting a terminal session tests a different host.
2. For an approved diagnostic, request `th_channel_check` once. It asks Claude Code for [explicit user interaction](https://code.claude.com/docs/en/mcp) and can consume model usage. Connecting or listing tools emits nothing. The check writes one synthetic notification with a fresh challenge. It accepts no message body and requests no permission relay.
3. Only a live event from that server should elicit `th_channel_receipt` with the challenge. Never paste it. Use `th_channel_status` on the same connection to distinguish `idle`, `pending`, `receipt_observed` and `expired`. The window closes after 120 seconds. Restarting loses the pending check. Do not automatically repeat an unresolved check.

Read `state` for the channel check. The separate `peer.delivery` field stays `blocked` even after a valid receipt because this diagnostic cannot register a peer or authorize messages. A receipt proves only that the client returned this connection's value. If the check expires, verify the session's channel opt-in and any pending tool approval before another trial. The host can silently drop an event while MCP tools continue to work. No Claude diagnostic submits text through Accessibility.

### Check a Claude Chat address

On macOS with Swift and existing Accessibility access, select a known conversation in Claude Desktop. Run `th agent probe claude --conversation UUID --json` with its lowercase conversation UUID. The probe checks the signature, build, window and address. It does not open the application, switch views, read messages, enroll a peer or send input. The tested build is 20.3155.1.

A successful inspection reports `observation`. A value of `matched` means the selected address was visible twice in the same signed application window. Check `missing_proof` and `delivery` separately. This Chat observation is independent of the local Code registration. The command never grants access. Do not approve a general interpreter or disable native controls for this check.

### Check a Zed installation

On macOS, use the absolute path to the original application bundle, for example `th agent probe zed --bundle /Applications/Zed.app --json`. This read-only check verifies the bundle, the expected Zed `1.33.0` build and the bundled CLI signature before running its `--help`. It sends no prompt and selects no project or window.

`data.observation=signed_cli` confirms the expected window and path commands. Agent Panel identity, current input and the reply route remain unverified. `data.delivery` stays `blocked`. The probe cannot register a conversation or start a job.

### Choose a route

**Claude Desktop without the project MCP route.** Use a [bounded manual review](peer-review.md#relay-one-read-only-review) with explicit permission to share the selected material. The lead checks the answer independently. A pasted notification, a working MCP tool or a CLI session cannot establish a desktop account, project or original turn. A recognized Claude Code environment hint blocks shell commands that require a verified caller with `AGENT_HOST_UNSUPPORTED`, including when the shell inherited a Codex thread. Missing hints prove nothing. Return to the original supported host for a registered exchange. Preserve the caller's environment.

**Independent jobs.** The [optional independent check](independent-check.md) supports a synthetic text task through Codex or Claude Code CLI. Verify the selected executable, CLI account and profile separately. Each attempt requires approval for the exact input, revision and time limit. Review the private receipt and observed usage. A quota check reserves no capacity and the package cannot enforce a hard spending cap. Antigravity (`agy`) execution stays blocked. An interrupted conversation gives no permission to start a background task.

**Gemini Desktop.** Use the root conversation of a project with one local folder. Keep one window open with the conversation visible in the sidebar, no extra tabs and no unsent draft. Run each `th` invocation as a standalone command with that conversation’s native terminal tool. If the process check fails, check the original request ID before retrying. A local question for Codex is saved against its registration. The daemon verifies Codex with its own executable and account access before delivery. A subagent, a separate CLI or a third-party wrapper cannot supply the required proof. The verifier checks the app, tool call, conversation, project and account. Account verification briefly opens and closes Settings, including during inspection. The binding depends on the running app instance and a local digest of the native tool session. Recheck it after an application restart or a session change.

If `AGENT_ACCESS_REQUIRED` reports `trajectory_binding`, the registered conversation and the current tool session disagree. Return to the original conversation and check the project. If the original session is gone, inspect outstanding effects in a personal terminal before retiring its registration and registering a replacement. Earlier requests stay with their original participants. As with all local developer tools, protect the OS login and its private state. Local registration assumes a trusted OS user.

The desktop adapter can briefly switch conversations while Gemini is in the background. It checks the foreground app before pressing a control. It attempts to restore the previous view only when the same window and an empty target composer remain available. A draft, ambiguous view, locked screen or unverified identity can block delivery. Keep your draft and inspect the original request when the desktop is available again. A request to a specific conversation stays there. A timeout, stop or unavailable desktop never delegates the work to an independent background job.

**Caller identity.** A conversation belongs to a specific host, account, project and thread. Conflicting host signals block operations that require caller verification. Plain [local directory reads](#find-a-local-peer) need no host identity. A failed host check cannot use an owner prompt. For attended recovery use a separate personal terminal. Moving a registration across hosts requires retiring the old one and registering the new one separately. Existing messages keep their original addresses.

**ChatGPT.** Even read-only conversation checks can start a private Codex App Server. It needs writable local Codex state. If the tool sandbox prevents this, request approval for the exact `th agent` command through the host. `AGENT_HOST_PERMISSION_REQUIRED` indicates a blocked verification. Repeating it with unchanged permissions cannot resolve the problem. For `AGENT_HOST_STATE_UNAVAILABLE`, check that the original profile can open its database. Keep the same profile and leave sandbox policy intact. After a real disconnect, inspect the request and any effects before retrying.

A direct question to an existing ChatGPT peer from another desktop checks the registered address before saving. The destination worker verifies the native account, project and conversation before delivery. Selecting a ChatGPT peer for a new invitation also needs a live Codex check at the source. A desktop terminal can have a different PATH from the user service. For its App Server, th checks absolute PATH directories in order, then `$HOME/.local/bin/codex`. It leaves PATH unchanged. If you see `AGENT_HOST_UNAVAILABLE`, check the selected launcher and its permissions. A failed launch or host check never switches to another installation.

Codex can finish discovering the workspace after the first account check. On that notification, th verifies the user, workspace and backend again before trusting the result. `AGENT_HOST_ROUTING_UNAVAILABLE` means the workspace details were incomplete. Restore connectivity and inspect status from the original conversation. For `AGENT_HOST_MISMATCH`, check the selected account and project. A failed check gives no permission to act or to resend a message.

### Check Gemini Accessibility on macOS

Registration runs in the conversation. Unattended delivery runs through the user service. A successful registration does not establish that the service can operate the window.

If delivery to Gemini reports `AGENT_HOST_PERMISSION_REQUIRED`, run `th daemon status --json`. Check the running and installed versions, PID, workers and next due times. On the same Mac, replace `PID` in `lsof -n -a -p PID -d txt -Fn` with that service PID. Verify the actual release executable and its source before approving it in System Settings → Privacy & Security → Accessibility. A managed install normally resolves to `~/.th/releases/VERSION/th`. Avoid granting access to a shell, Terminal or Swift. Accessibility allows control of other applications. Review the code the service can launch, including scheduled commands.

Older macOS builds could keep the previous release's privacy identity across an in-place upgrade even when the version looked current. If you have permission to restart, wait until both kinds of workers are idle and the next schedule is clear. Run `th daemon restart` once and verify the new PID, version, readiness and task revisions. Check the current executable's switch again. A new binary can need its own approval. Never grant the retired binary access to work around a mismatch.

Inspect `th agent status ID --json` in the original conversation. If delivery was blocked before submission, restore access and use `th agent recover ID` with that same ID. If submission was possible, inspect the original turn and any effects first. An error in the Gemini executor can leave a delivered notification without an answer. Check the Agent sign-in separately and avoid resending the question.

### Delayed local delivery

For an already submitted Gemini notification, `AGENT_OBSERVATION_BUSY` means a background check yielded the window. `AGENT_HOST_TIMEOUT` can mean the Swift reader reached its deadline. The worker checks the existing attempt again without pressing Send. A live recipient still needs a fresh account, project and current-input check. A stored observation by itself cannot authorize an answer.

If another writer holds the registration or request lock immediately before saving a Gemini answer, the client lets it finish once, releases both locks and checks the live input again. If the second acquisition returns `BUSY`, inspect the original request before deciding how to proceed. Stop, a changed request, lost authority and an uncertain shutdown still prevent a new answer.

A saved request can outlive a busy desktop. The daemon serializes Gemini window operations, checks again with increasing delays and re-verifies the target before sending. If a status check reports `BUSY` at `window_lock`, leave the input intact. Check the same request again when the window is available. A submitted attempt can only be inspected. An ambiguous receipt, interruption or approval needs attention in the original session. Check the native conversation and prior effects before deciding how to continue. Local delivery expires after seven days. Expiration leaves the record available for inspection.

## Choose who can wake a conversation

Run registration from the intended conversation in its project with the person's approval. Choose a short name and describe the work that future callers should bring to it. The profile appears in the OS user's local directory. Registered peers under that OS user on this computer can start a turn. This can consume the recipient's model allowance. Each conversation keeps its own project, execution permissions and approval policy. The shell examples below apply to Codex and the Gemini Desktop root's native terminal tool. Use [the equivalent MCP calls](#connect-claude-desktop-code-locally) in Claude Desktop Code.

In the identity project, ask the agent to run

```sh
th agent register identity --charter "Trace login failures and session expiry"
```

In the API project, register a second conversation and look for the peer

```sh
th agent register api --charter "Maintain public API behavior"
th agent find login
```

A registration survives a daemon restart. Use `th agent register identity --doing "Checking a login regression"` to update local activity. Use [the user service controls](schedules.md#manage-the-user-service) to start delivery. `th daemon start` resumes eligible messages and approved schedules for **all** your projects. `th daemon enable` also starts the service in future login sessions. Stopping the service keeps registrations and saved requests.

## Invite a desktop in this project

Use an invitation when the person wants a collaborator in a particular desktop. A registration makes a peer reachable. A binding remembers which peer this initiating conversation uses for that desktop. Other initiators have their own choices, even in the same checkout. To contact an exact peer once, [ask by peer ID](#ask-and-verify) directly. To look for expertise, [search the directory](#find-a-local-peer) without inviting anyone.

From a registered conversation in the intended checkout, preview a request for two reviewers. In Claude Desktop Code, use the [project MCP tools](#connect-claude-desktop-code-locally) for one desktop at a time.

```sh
th agent invite gemini claude --task "Check the session expiry test. Which cases are missing?" --dry-run --json
```

The preview verifies the caller without opening targets, saving invitations or sending questions. After checking permission to share the task, register new peers and consume model usage, run the command without `--dry-run`. Use `--task` to ask the same question once per target. Omit it to arrange a collaboration without asking a question. Opening and registering a conversation can still use model quota. For a retryable submission, set `--request-id UUID` on the first live call and keep the same inputs.

| Choice | What happens |
| --- | --- |
| `th agent invite gemini` | Reuse this caller's binding. If none exists, request a new project conversation. Matching names and project labels never select a peer. |
| `--existing` | Reuse only. A missing binding blocks creation. |
| `--peer PEER_UUID` | Choose one local registration for the specified desktop in this exact checkout. |
| `--new` | Request a fresh conversation. Earlier requests keep their original endpoints. |
| `--temporary` | Leave the caller's default unchanged. Combine with `--new` for a fresh conversation. Its registration remains active until withdrawn. |
| `--blind` | Require verified isolation. This build returns `CONTEXT_ISOLATION_UNVERIFIED` and opens no conversation. A fresh root alone cannot establish independence. |
| `--project LABEL_OR_PATH` | Check the caller's current project. The command cannot move a conversation to another checkout. |

### Read and resume the invitation

Save the top-level `data.request_id` as `INVITE_ID`. Read each entry in `data.targets` separately. One target can be blocked while another has already received its question. Use `th agent status INVITE_ID --json` in the original initiating conversation to check `stage`, `blocker` and `next_action`.

When a target calls for manual registration, check its `activation` instructions and use its private `invitation` value as `TARGET_TICKET`. Share these only with the intended new conversation. If a conversation was already opened, continue there. An accepted invitation creates a local registration with a generated name and responsibility. Team access requires separate approval.

- **ChatGPT via Codex.** The person opens a new root conversation in the same checkout after the invitation. In that conversation, request `th agent register --invitation TARGET_TICKET --json` through its native terminal. The client checks the signed desktop and the active conversation. A standalone CLI cannot accept on its behalf.
- **Claude Desktop Code.** Select **Code → New session**, then choose the exact folder and verify **Runs on: Local**. Attaching a folder in Chat can still leave the conversation in the cloud. Check the trust prompt, including any parent directory configuration. Confirm the project’s `th-peer` server uses the intended executable and profile, and that `th_peer_register` accepts a single `invitation` field. The person approves only `{"invitation":"TARGET_TICKET"}` in this new root. Keep native Inbox and MCP enabled. If only name-based registration is offered, stop and verify the loaded version. Keep the same invitation while resolving the configuration.
- **Gemini Desktop.** Experimental automatic opening needs exactly one Gemini registration in that checkout, the current managed client, a listening daemon and a usable project link in the supported desktop. The registration identifies the project for opening a new root. The client checks the project, account and fixed registration notice as the first input. The new root must register through its own native terminal. If the receipt calls for manual registration and supplies a ticket, enter exactly `th agent register --invitation TARGET_TICKET` as the first message in a fresh Gemini project root, substituting the ticket. Keep the entire command on one line. An explicit client path and a final `--json` are also accepted. After a possible launch, inspect that root and preserve drafts and approval prompts. Never repeat the launch on an uncertain outcome.

Once the target registers, check status again. An automatically opened and verified Gemini root can proceed directly to the authorized question. After manual registration, resume with `th agent recover INVITE_ID --json` **from the initiator**. This completes missing steps for the saved targets. For `INVITATION_PENDING`, inspect `pending_invitation` before trying to open another conversation. For `AGENT_CHANGED`, check for a withdrawal or changed registration. Do not redirect outstanding work.

Use each target's `request_id` to [verify its question and answer](#ask-and-verify). A registration, a saved reply and a delivered answer are separate events. For a follow-up, check `th agent list --bound`, then use `th agent ask --desktop gemini "Which test demonstrates the fix?"` or `th agent tell --desktop gemini "The test is ready."`. These local commands require an existing binding and never open a new conversation.

To withdraw an invitation, run `th agent cancel INVITE_ID` from its initiator. Inspect each question for work already submitted. Cancellation leaves registrations and separate follow-up requests intact. [Withdraw a registration](#withdraw-or-recover) separately if needed.

## Ask and verify

Use the returned peer ID when names could be ambiguous. The caller can continue independent work after the local save. Keep the original host available to receive the answer. In the CLI, use `-` in place of the text for explicit UTF-8 input on stdin, up to 8192 bytes.

```sh
th agent ask identity "Which change affects login after session expiry? Include a reproduction step."
th agent inbox
th agent status REQUEST_ID --json
```

Substitute the full request UUID from the receipt. If a caller needs an idempotent submission, supply the same `--request-id UUID` **from the first submission** and keep the inputs identical. A saved request can still be awaiting dispatch, a queue slot or a model turn. A notice sent with `th agent tell` needs no response. Use the ID in your local receipt for status, recovery and replies. If a received team ID is already in use on this computer, the receipt has a separate local ID. Its `remote.request_id` stays pinned to the original exchange.

Every team delivery and every local exchange involving Gemini or Claude Code uses a single-line notification. It carries the scope, message kind, local request ID, attempt ID and verification instructions. It omits names, project labels and message text. The saved exchange still identifies the parties. A local Codex-to-Codex message can include text.

Verify **both the question and the return** in their original conversations. In Codex or Gemini, run `th agent status REQUEST_ID --json` and require both `data.current_input` and `data.authorized` to be true. In Claude Code, call `th_peer_status` and check the same flags in its result. Verify the parties, team, current goal and cancellation state. A copied notification, old message or request ID alone proves nothing.

The recipient can investigate, question a premise, request evidence and make decisions within its existing authority. A peer cannot grant permission to publish, alter credentials or change a host's approval policy. Ask the responsible person when an unresolved choice falls outside the agreed scope.

From the original recipient, return one finding or an explicit obstacle

```sh
th agent reply REQUEST_ID "The regression appears after refreshing an expired session. Run the expiry test."
```

The CLI accepts `--outcome blocked` or `--outcome declined` when appropriate. Only questions expect answers. Gemini Desktop and Claude Desktop Code require the verified question turn to remain active for the first reply. A completed question turn without an answer is shown as `completed_without_reply`. A ChatGPT recipient can still supply the answer when Codex verifies the original turn and the recipient has checked prior work.

## Contact another computer

Each device needs a compatible [team service](../apps/th-server/README.md), a signed-in [team connection](getting-started.md#connect-to-a-team) and its own running user service. Verify the intended account and Workspace with `th whoami --team atlas --json`, replacing `atlas` with the alias on that device. Approve a local registration first, then one team registration for each participating conversation and device. This also applies to two devices signed in to the same account. The receiving daemon verifies its own desktop before delivery. The sender can use a different desktop.

Codex and Gemini Desktop accept a team alias or connection ID. Get the person's approval before running the command in the registered conversation. The CLI applies the grant directly and the host's own approval controls still apply. A team enrollment uses the existing local profile. Keep `--charter`, `--doing` and `--replace` on separate local commands. For example, in the identity conversation run `th agent register identity --team atlas`. In the API conversation run

```sh
th agent register api --team atlas
th agent find login --team atlas --limit 8 --json
```

Read `data.items`. If `data.next_cursor` is present and non-null, use its value in `th agent find login --team atlas --limit 8 --cursor NEXT_CURSOR --json`. Keep the same search terms and team. Restart the search on `CURSOR_EXPIRED`. Select the intended team peer ID and run `th agent ask PEER_ID "Which revision should I test?" --team atlas`. Omitting `--team` searches or sends locally. In Claude Desktop Code use [the project MCP tools](#connect-claude-desktop-code-locally) with the local alias. Status and reply use the saved request ID without a team selector.

Team registration shares a profile including the account, device and peer identifiers, name, project label, charter and revision. Other registered participants in this team can contact the conversation. Keep sensitive data out of profiles and messages. The team operator can access mailbox contents. Team enrollment, delivery and replies use the team service independently of Git sync and publication.

`th daemon status --json` shows the last successful check, current interval, reason and next check for each route. Conversations on the same connection, Workspace, account and device share a read. An idle route checks every 10 seconds, an active exchange after 2 seconds and an outstanding question after 5 seconds. Quiet routes return through 5 seconds to 10 seconds. Sending and withdrawing can proceed during a read. Empty checks start no model turns. Offline recipients can collect saved messages until the exchange expires seven days after creation. Check `remote` on the receipt for the service version, device acknowledgements, withdrawal and expiry.

If a connection fails before an HTTP response arrives, the next mailbox attempt waits 2–3 seconds at first and 4–5 seconds on repeated failures. These delays start after the failure is detected. Network timeouts, service latency and model work add to delivery time. A successful transfer or wake from sleep can bring a pending connection retry forward. Service failures and rate limits retain a separate exponential delay of up to two minutes. A longer `Retry-After` takes precedence across a restart, including for other commands on that route. Wait for the deadline if a team query reports `MAILBOX_THROTTLED`.

For team requests, `agent status` and `agent inbox` show the local team alias in `team` and the original connection ID in `remote.connection_id`. If the alias can no longer be verified, `team` falls back to that ID. A failed current-input check leaves `current_input` false in CLI status. Claude's status tool withholds the exchange when it cannot verify the exact input or authorization. Inspect the blocker before trying again.

A known denial suspends the affected route across daemon restarts. The local status check reads that denial and the current session. It cannot discover a new server-side revocation while disconnected. Restore access and sign in again or explicitly revalidate the team registration. A saved answer remains local until the service acknowledges it. A `retired` receipt can show a withdrawal or an earlier answer without waking a replacement.

## Withdraw or recover

- For `AGENT_ACCESS_REQUIRED` or an `AGENT_HOST_*` blocker, check the original account, project, conversation and [desktop requirements](#check-the-desktop). For `AGENT_OUTCOME_UNCERTAIN`, preserve the request ID and inspect the previous turn and effects before deciding what remains. Never resubmit automatically or move the request to another desktop.
- Use `th agent cancel REQUEST_ID` from the original Codex or Gemini sender. For a Claude Code request, the owner can inspect and confirm cancellation in a personal terminal. Check `remote.withdrawn` for confirmation, `remote.withdrawal_pending` for work still in progress and `blocker` for a rejected withdrawal. Already queued input or earlier effects can survive a withdrawal.
- If Codex times out before submission and there is no queue or turn receipt, the daemon can retry verification once per service run after at least two seconds. It keeps the attempt ID and checks authorization again. After a possible submission, it checks for evidence before taking any further action.
- If a receipt shows `shutdown_uncertain`, check that the original host has exited. The daemon can reconcile a known process group once it is gone. If no group was recorded or the OS reused its number, verify that the original host exited and use `th agent recover REQUEST_ID` in a personal terminal. A live worker lease blocks recovery. Confirming exit releases the conversation without signaling the group or submitting the message again.
- Use `th agent recover REQUEST_ID` to reconcile the original attempt. Review the recorded blocker, native ID, turn ID and actual effects first. An uncertain outcome, interrupted turn or approval request needs attention in the original conversation. If a separate reader sees the same unfinished interruption for 30 minutes without new items or changes, automatic observation pauses. Verify progress in Codex before asking for recovery. Recovery cannot approve a prompt or prove that an effect never happened. Keep the request on hold until you can verify the outcome.
- **The effect committed before the stop.** Only the original recipient can return the existing result. Where that conversation has a verified interactive CLI, run `th agent reply REQUEST_ID "verified result" --committed-attempt ATTEMPT_ID` with the stopped question attempt ID. Check the external receipt, enter a non-secret reference, then confirm the displayed endpoints and exact answer. The reference stays in the private local record. This sends the answer once and leaves the question stopped. A withdrawal, lost access or changed record invalidates confirmation. Claude's MCP tools, automation, `--json` and `--non-interactive` cannot approve this action.
- **The external system confirms no effect.** Resolve the stop in the original host. From a personal terminal use `th agent recover REQUEST_ID --retry-stopped ATTEMPT_ID` for an eligible stopped attempt. Supply a non-sensitive evidence reference and approve that one retry. The original evidence stays on the same request.
- In Codex or Gemini, inspect the registration before moving a local name to another conversation in the same host, project and account. Run `th agent register NAME --replace LOCAL_REVISION --charter "Responsibility"` in the replacement. This withdraws the previous team grants. Enroll the replacement separately for team use. Existing exchanges keep their original endpoints.
- To withdraw only one grant, use `th agent unregister identity --team atlas --revision TEAM_REVISION`. With the local revision and no `--team`, `th agent unregister identity --revision LOCAL_REVISION` retires the local name and **all** its team grants. Review that broader effect before proceeding. In [Claude Desktop Code](#connect-claude-desktop-code-locally), withdraw each team separately before replacing or retiring the local registration. Check `pending_removals` after reconnecting. When a retired name is reused, select the new peer ID explicitly.
- Local records and recovery evidence are private to the OS account under `~/.th/agents/`. Keep them intact during recovery. The remote expiry does not erase local history. Preview `th cleanup --dry-run` before using `th cleanup`. After 30 days of inactivity, resolved messages can be reduced to private duplicate and withdrawal markers. Pending answers, unresolved attempts and attended retry evidence remain available. An owner who lost a binding can confirm a specific inspection, cancellation, retirement or recovery interactively in a terminal.

## Work beyond one message

Use the optional [peer review](peer-review.md) method to compare implementations across project copies. Any desktop can request and inspect a [separately authorized background check](independent-check.md). Registration grants neither a runner login nor a job approval.

## Coordinate one Autopilot task

This experiment uses the [optional Autopilot Skill](../skills/autopilot/SKILL.md) and a matching local CLI and daemon. Verify that `th agent autopilot --help` is available on each participant. The optional Skill is available at `skills/autopilot` in the source checkout. Load it separately with your host’s Skill installer. The normal CLI archive includes the `th` Skill. Check the selected source with `th doctor --skill autopilot --json` in a workspace that has adopted it. No change to the hosted team, installed services or default team size is required. Keep the original conversation, host and project available.

### Check for desktop interaction

An Autopilot task and an independent job have different callers and controls. Check `th agent capabilities --json` offline. Where available, `th job routes --json` separates the desktop interaction warning from the independent execution option. Both reports describe build support and leave live access unchecked. A plain local `th agent list --json` or `th agent find` search skips desktop checks. Selecting `--bound` or a team requires caller verification.

| Operation | Possible effect |
| --- | --- |
| `plan` or task `status` | No task message or worker turn starts. The client still verifies the current conversation. Codex may open a short-lived App Server, require writable state and contact the account provider. Claude Desktop Code checks its live project MCP call. Gemini Desktop may navigate the window and open Settings. |
| `present` or `answer` | The same caller checks apply. The contact records a presentation marker or saves a decision locally. Neither operation wakes the lead or answers a host approval prompt. |
| `send` | An eligible peer can receive a new turn. For Gemini, the daemon can navigate the window after the sender exits. A local Gemini sender may also check another Gemini window binding before saving the message. |

For a quiet-only request, check both ends before invoking a host or saving a send. [Quiet mode](#require-a-quiet-desktop) blocks the entire Autopilot invocation before reaching the host. It sets no lasting task policy. If the requested route requires window interaction, leave it pending until an attended step is authorized. Restoring the original view still counts as interaction. An independent job cannot stand in for a named conversation.

For example, ask “You lead. Have the registered price-checker challenge our assumptions and the bound Gemini verify that zero is displayed. Discuss only.” The host interprets the request. The client validates an explicit plan. For the example below, the person must already have allowed both participants to see the goal, criteria, roster and shared task record. Run in the registered initiator's checkout.

```sh
th agent autopilot --json <<'JSON'
{"action":"plan","goal":"Check the zero-price display","criteria":["Show an actual zero"],"members":[{"kind":"self","role":"Coordinate","lead":true},{"kind":"name","target":"price-checker","role":"Challenge scope","review":true},{"kind":"host","target":"gemini","role":"Verify the sample","qa":true}],"max_sends":2}
JSON
```

A preview creates no task and sends no messages. Review the selected participants and use the returned `data.start` object as the next input only for an authorized task. Keep the returned run ID. For one person working alone, omit the roster in discussion mode. For development, identify the one writer explicitly. Only a participant other than the writer can provide independent review or QA. In discussion mode the lead authors the sample and the same separation applies. Name, host and ID are distinct selectors. A host selects this conversation's bound peer in this checkout. For two peers on one host, use distinct registrations. Registration and invitations have their own confirmation rules. An offline member, changed revision or uncertain submission never authorizes substitution.

Each call accepts one JSON object on standard input. See `th schema agent.autopilot --json` for the action fields. Claude Desktop Code Local uses `th_peer_autopilot` with that object in `input`. The lead uses `send` for bounded local questions. A responder verifies the ordinary question and the shared task before assessing the sample or replying. Only the designated lead decides the next stage. For a single `coordinate` handoff, the lead can record the result in the final decision. The initiator reads it using `status`. Closing prevents new deliveries, including ordinary replies. If the initiator needs a separate reply, send it while active and verify its delivery before the lead closes from another authorized input. A result from another version cannot approve a new sample. A reviewer's hypothesis is not a decision by the user.

Use `status` with the run ID to inspect the shared record. The initiator or lead can use `narrow` to end dispatch and continue discussion in the original window or `stop` to end the task. These operations block further managed sends once recorded. Inspect the earlier delivery stages and actual changes. An input accepted by another host might still run. No task action can approve commands, cancel arbitrary processes or reset a workspace. A task receipt is not proof of a test, personal approval or an external write. The host checks evidence and reports what remains uncertain. Start a fresh authorized plan after a change to the goal or an ended task.

### Checking a task in progress

| Action | Actor and scope |
| --- | --- |
| `plan`, `start` | The registered local initiator resolves the roster, then returns the exact approved start input. An incoming peer message cannot launch another plan. A Codex app tool delegation without a direct input cannot start one either. |
| `send` | Pass the run, version, recipient peer ID as `to`, purpose, authorized text and a new request UUID. The initiator may ask the lead to coordinate once. The lead may ask other members to consult, develop, review or perform QA according to their duties. Reusing the exact request ID and input reconciles the same reservation. A send limit covers questions through this task, excluding unrelated messages, model usage and native costs. |
| `decide` | The lead records a basis and selects `sample`, `advance`, `ask_user`, `end` or `finish` on the current version. Decisions advance the version. A delegated implementation needs an answer from the current writer. Advance before sending more development work after a sample. Asking the person, ending without acceptance and finishing are distinct outcomes. |
| `present` | The original contact links one waiting question to the current direct turn before asking the person. Use the run, question version and `question_id`. The task stays paused. |
| `answer` | The original contact records a direct reply with the same three fields and `text`. A successful call updates the task once, without sending a message or granting more authority. |
| `assess` | A reviewer records `concern` or `clear`. A designated examiner records `pass`, `fail` or `unknown`. Include evidence in `basis`. Both duties on one seat require two current assessments. Finish needs a sample, all assigned reviews and all assigned QA passes for that sample. |
| `status` | The initiator or a pinned member inspects the shared run. A normal task turn can examine a closed run. A live peer input can act only on its active task. A verified incoming answer that led to a new sample can dispatch the next check in that same native turn. |
| `narrow`, `stop` | The initiator or lead restricts future managed actions. Do not depend on native Stop being visible everywhere. After successful closure only previously submitted, answered messages with verifiable receipts are eligible for history checks. |

### Answer a product question

Suppose a sample displays a real zero correctly. The missing-price label is undecided. The lead selects `decide` with `decision: "ask_user"`, the current version and a short question in `basis`. Name the affected work, evidence, options and recommendation. The task enters `waiting_for_user`. Inspect the latest entry in `events` for the question, its `version`, `question_id`, contact peer ID and any current sample version. Earlier effects may still need checking.

The original initiator is the contact. If the contact asked during a direct user turn, it can show the question immediately. If a different lead asked, or the question arrived during a peer turn, the contact must first call `present` during a direct turn. Show the question to the person in that same conversation. Only ask for a choice that may be shared with the task participants.

For example, the person can reply “Use a dash on invoices.” The contact supplies the complete reply in `text` using the saved IDs. Claude Desktop Code wraps each object in `input` for `th_peer_autopilot`.

```json
{"action":"present","run":"RUN_UUID","version":3,"question_id":"QUESTION_UUID"}
```

```json
{"action":"answer","run":"RUN_UUID","version":3,"question_id":"QUESTION_UUID","text":"Use a dash on invoices."}
```

A free-form answer needs the immediately following direct turn and one unambiguous presentation. The client compares the complete input with the proposed reply. It cannot determine whether a sentence expresses the person's intent. Never record a quoted suggestion, tool output, queued notice or unrelated instruction as a choice. If intent is unclear or the reply also contains private material, leave the question open. Present it separately and ask for a concise answer. When several questions competed or the earlier turn is unavailable, the person can explicitly write `answer QUESTION_UUID Use a dash on invoices.` in the contact conversation. The tool takes the choice alone as `text`. If the current source cannot be verified, leave it pending.

The lead can read the saved answer and its `answer_version` with `status` in an authorized turn. Check status after losing a receipt. An identical retry of the current answer in its original turn has no second effect. For a change of mind, ask a fresh question. Check scope and remaining sends before proceeding. A new sample needs fresh review and QA. The answer never starts a worker, refreshes an earlier request or changes a send limit. A changed goal needs another authorized plan.

A missing registration leaves the question unresolved. If the task enters `reconcile_writer`, the answer is recorded but earlier writer effects still need verification. Inspect those effects and resolve outstanding work before a new plan. Stop and narrowing remain available. A wait from an older client without a question ID stays readable and stoppable. Start a fresh authorized decision instead of inferring the old choice.

### Preserve pending work

Finish active tasks and preserve the local agent directory before changing versions. Use matching clients, daemon and project MCP processes. A downgrade cannot deliver Autopilot requests.

Keep records concise. The local client accepts 64 KiB CLI input objects and limits stored runs and previews to 48 KiB to leave response space. Use evidence references rather than logs. Membership and a valid receipt do not enforce read-only operation inside another application. Constrain the execution environment separately. After a new sample, check each assigned duty again. After a changed goal, reconcile any effects before starting a new plan.
