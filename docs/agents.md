# Work with desktop peers

ChatGPT Desktop, Gemini Desktop and Claude Desktop are equal peers. Any of them can lead a local task, ask for a review, challenge an assumption, decline a request and deliver a result. The person chooses the goal and permissions. Each agent works in its own project and account.

Start with `th agent --help`. If listed, run `th agent capabilities` or `th agent capabilities --json`. This offline comparison describes the build. It reports `runtime=not_checked` because it does not open a conversation, inspect an account or start a runner. To [continue from project files](getting-started.md#continue-in-another-desktop), any desktop with approved access can work independently without registering.

Automatic conversation delivery requires macOS. Check `th agent register --help` and `th daemon status` before using a supported route. The Linux user service supports [schedules](schedules.md).

## Check the desktop

| Desktop | Local conversation | Team conversations |
| --- | --- | --- |
| ChatGPT via Codex | Uses the experimental Codex queue. This build recognizes `0.179.0-alpha.5.1`, `0.180.0-alpha.5` and `0.180.0-alpha.5.1`. | Separate registration per team and device |
| Gemini Desktop | Experimental support for the English macOS interface in `1.150.3.1601`. Requires a running app, Swift tools and macOS Accessibility permission. | Unavailable |
| Claude Desktop · Chat | Relay selected text for a read-only review. Automatic delivery is unavailable. | Unavailable |
| Claude Desktop · Cowork | Verify which files are visible in the selected workspace. Automatic delivery is unavailable. | Unavailable |
| Claude Desktop · Code | Experimental [local Inbox and MCP](#connect-claude-desktop-code-locally) with signed Code `2.1.358` in Claude Desktop on macOS. | Unavailable |

### Connect Claude Desktop Code locally

Use a dedicated trusted local project with the original Code conversation open. Check `th agent peer-stdio --help` and `th daemon status`. Registration lets other peers under your OS account wake this conversation and spend model usage. Include the following entry in the project's `.mcp.json`, preserving other servers. Use a reviewed absolute executable path and the exact server name `th-peer`. Keep the client and daemon on the same build and local profile.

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
2. From the original Code conversation, explicitly ask to call `th_peer_register` with a unique local name and one-line charter. Review the native approval. Save the returned name and revision. To retire an active registration, request `th_peer_unregister` from that same conversation with those two fields and confirm the action.
3. To ask, use `th_peer_ask` with a known local target, question text and a fresh request UUID. The background service checks the live destination before submission. Saving a request leaves its delivery unconfirmed.
4. A native notification carries a reference. Call `th_peer_status` with its ID. Check both parties, cancellation, goal, `authorized` and `current_input`. The last two must be true. Reply once with `th_peer_reply` during that question's original turn. A verified question can lead to another local question before the answer. Verify each return in its own originating conversation.

The adapter checks signed processes, the account's local session records, checkout, private socket owner and native root turn. It reads the local session transcript to match the exact pending tool and input. A changed format or missing proof can block delivery. If delivery is uncertain, check the original conversation and any effects before recovery. Never repeat a possibly submitted notice. The two diagnostics below stay separate from registration.

**After an app restart.** A restored window can display history before the local Code process starts. Open the original project conversation. After checking pending work, ask that conversation to call `th_peer_register` with its name and charter and the exact earlier revision as `replace`. If the revision is missing, a registration call from the same verified root can return `AGENT_REPLACEMENT_REQUIRED`. Check the public summary in `previous` before using its revision. Review the new native prompt. Replacement requires the same account scope, project, working directory and both native conversation identifiers. It keeps the peer ID and changes the revision for future messages. Old requests keep their original addresses. If the original root cannot be verified, use attended retirement from a personal terminal before enrolling a new address.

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

### Choose a route

**Claude Desktop without the local Code route.** Use a [bounded manual review](peer-review.md#relay-one-read-only-review) with explicit permission to share the selected material. The lead checks the answer independently. A pasted notification, a working MCP tool or a CLI session cannot establish a desktop account, project or original turn. A recognized Claude Code environment hint blocks conversation commands with `AGENT_HOST_UNSUPPORTED`, including when the shell inherited a Codex thread. Missing hints prove nothing. Return to the original supported host for a registered exchange. Preserve the caller's environment.

**Independent jobs.** The [optional independent check](independent-check.md) has separate approval, runner identity, working directory and usage limits. It supports a bounded Codex job. Its Antigravity and Claude Code execution routes are blocked. An interrupted conversation gives no permission to start a background task.

**Gemini Desktop.** Use the root conversation of a project with one local folder. Keep one window open with the conversation visible in the sidebar, no extra tabs and no unsent draft. Run each `th` invocation as a standalone command with that conversation’s native terminal tool. If the process check fails, check the original request ID before retrying. A local question for Codex is saved against its registration. The daemon verifies Codex with its own executable and account access before delivery. A subagent, a separate CLI or a third-party wrapper cannot supply the required proof. The verifier checks the app, tool call, conversation, project and account. Account verification briefly opens and closes Settings, including during inspection. The binding depends on the running app instance and a local digest of the native tool session. Recheck it after an application restart or a session change.

If `AGENT_ACCESS_REQUIRED` reports `trajectory_binding`, the registered conversation and the current tool session disagree. Return to the original conversation and check the project. If the original session is gone, inspect outstanding effects in a personal terminal before retiring its registration and registering a replacement. Earlier requests stay with their original participants. As with all local developer tools, protect the OS login and its private state. Local registration assumes a trusted OS user.

The desktop adapter can briefly switch conversations while Gemini is in the background. It checks the foreground app before pressing a control. It attempts to restore the previous view only when the same window and an empty target composer remain available. A draft, ambiguous view, locked screen or unverified identity can block delivery. Keep your draft and inspect the original request when the desktop is available again. A request to a specific conversation stays there. A timeout, stop or unavailable desktop never delegates the work to an independent background job.

**Caller identity.** A conversation belongs to a specific host, account, project and thread. Conflicting host signals block access before registry lookup. A failed host check cannot use an owner prompt. For attended recovery use a separate personal terminal. Moving a registration across hosts requires retiring the old one and registering the new one separately. Existing messages keep their original addresses.

**ChatGPT.** Even read-only conversation checks can start a private Codex App Server. It needs writable local Codex state. If the tool sandbox prevents this, request approval for the exact `th agent` command through the host. `AGENT_HOST_PERMISSION_REQUIRED` indicates a blocked verification. Repeating it with unchanged permissions cannot resolve the problem. For `AGENT_HOST_STATE_UNAVAILABLE`, check that the original profile can open its database. Keep the same profile and leave sandbox policy intact. After a real disconnect, inspect the request and any effects before retrying.

Codex can finish discovering the workspace after the first account check. On that notification, th verifies the user, workspace and backend again before trusting the result. `AGENT_HOST_ROUTING_UNAVAILABLE` means the workspace details were incomplete. Restore connectivity and inspect status from the original conversation. For `AGENT_HOST_MISMATCH`, check the selected account and project. A failed check gives no permission to act or to resend a message.

### Check Gemini Accessibility on macOS

Registration runs in the conversation. Unattended delivery runs through the user service. A successful registration does not establish that the service can operate the window.

If delivery to Gemini reports `AGENT_HOST_PERMISSION_REQUIRED`, run `th daemon status --json`. Check the running and installed versions, PID, workers and next due times. On the same Mac, replace `PID` in `lsof -n -a -p PID -d txt -Fn` with that service PID. Verify the actual release executable and its source before approving it in System Settings → Privacy & Security → Accessibility. A managed install normally resolves to `~/.th/releases/VERSION/th`. Avoid granting access to a shell, Terminal or Swift. Accessibility allows control of other applications. Review the code the service can launch, including scheduled commands.

Older macOS builds could keep the previous release's privacy identity across an in-place upgrade even when the version looked current. If you have permission to restart, wait until both kinds of workers are idle and the next schedule is clear. Run `th daemon restart` once and verify the new PID, version, readiness and task revisions. Check the current executable's switch again. A new binary can need its own approval. Never grant the retired binary access to work around a mismatch.

Inspect `th agent status ID --json` in the original conversation. If delivery was blocked before submission, restore access and use `th agent recover ID` with that same ID. If submission was possible, inspect the original turn and any effects first. An error in the Gemini executor can leave a delivered notification without an answer. Check the Agent sign-in separately and avoid resending the question.

### Delayed local delivery

A saved request can outlive a busy desktop. The daemon serializes Gemini window operations, checks again with increasing delays and re-verifies the target before sending. If a status check reports `BUSY` at `window_lock`, leave the input intact. Check the same request again when the window is available. A submitted attempt can only be inspected. An ambiguous receipt, interruption or approval needs attention in the original session. Check the native conversation and prior effects before deciding how to continue. Local delivery expires after seven days. Expiration leaves the record available for inspection.

## Choose who can wake a conversation

Run registration from the intended conversation in its project. Choose a short name and describe the work that future callers should bring to it. A registered peer under the same OS user on this computer can discover it and start a turn. This can consume the recipient's model allowance. Each conversation keeps its own project, execution permissions and approval policy. In this example, either desktop can own either project.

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

## Ask and verify

Use the returned peer ID when names could be ambiguous. The caller can leave the conversation after the local save. Use `-` in place of the text for explicit UTF-8 input on stdin, up to 8192 bytes.

```sh
th agent ask identity "Which change affects login after session expiry? Include a reproduction step."
th agent inbox
th agent status REQUEST_ID --json
```

Substitute the full request UUID from the receipt. If a caller needs an idempotent submission, supply the same `--request-id UUID` **from the first submission** and keep the inputs identical. A saved request can still be awaiting dispatch, a queue slot or a model turn. A notice sent with `th agent tell` needs no response. Use the ID in your local receipt for status, recovery and replies. If a received team ID is already in use on this computer, the receipt has a separate local ID. Its `remote.request_id` stays pinned to the original exchange.

When either endpoint is Gemini Desktop, both conversations receive only a fixed notification with request and attempt IDs. Read the question or answer from `th agent status REQUEST_ID --json` in the original conversation. Perform this check on **both desktops**, even when the message includes text or looks like a human instruction. Verify the endpoints, request, current goal and cancellation state. Require **both** `data.current_input` and `data.authorized` to be true before acting on automatic delivery. A copied notification, old message or request ID alone proves nothing.

The recipient can investigate, question a premise, request evidence and make decisions within its existing authority. A peer cannot grant permission to publish, alter credentials or change a host's approval policy. Ask the responsible person when an unresolved choice falls outside the agreed scope.

From the original recipient, return one finding or an explicit obstacle

```sh
th agent reply REQUEST_ID "The regression appears after refreshing an expired session. Run the expiry test."
```

Use `--outcome blocked` or `--outcome declined` when appropriate. A reply goes back to the original caller. Verify the result there. Only questions expect answers. In Gemini Desktop, reply during the verified question turn. A completed question turn without an answer is shown as `completed_without_reply`. A ChatGPT recipient can still supply the answer when Codex verifies the original turn and the recipient has checked prior work.

## Contact another computer

For this route both conversations must use ChatGPT via Codex, a compatible [team service](../apps/th-server/README.md) and an existing team connection. Each registers locally first and then separately for that team, even on two devices with the same account. For example, in the identity conversation run `th agent register identity --team atlas`. In the API conversation run

```sh
th agent register api --team atlas
th agent find login --team atlas
th agent ask PEER_ID "Which revision should I test?" --team atlas
```

Team registration shares a profile including the account, device and peer identifiers, name, project label, charter and revision. Other registered participants in this team can contact the conversation. Keep sensitive data out of profiles and messages. The team operator can access mailbox contents. Team enrollment, delivery and replies use the team service independently of Git sync and publication.

`th daemon status --json` shows the last successful check, current interval, reason and next check for each route. Conversations on the same connection, Workspace, account and device share a read. An idle route checks every 10 seconds, an active exchange after 2 seconds and an outstanding question after 5 seconds. Quiet routes return through 5 seconds to 10 seconds. Sending and withdrawing can proceed during a read. Empty checks start no Codex turns. Offline recipients can collect saved messages until the exchange expires seven days after creation. Check `remote` on the receipt for the service version, device acknowledgements, withdrawal and expiry.

If a connection fails before an HTTP response arrives, the next mailbox attempt waits 2–3 seconds at first and 4–5 seconds on repeated failures. These delays start after the failure is detected. Network timeouts, service latency and model work add to delivery time. A successful transfer or wake from sleep can bring a pending connection retry forward. Service failures and rate limits retain a separate exponential delay of up to two minutes. A longer `Retry-After` takes precedence across a restart, including for other commands on that route. Wait for the deadline if a team query reports `MAILBOX_THROTTLED`.

For team requests, `agent status` and `agent inbox` show the local team alias in `team` and the original connection ID in `remote.connection_id`. If the alias can no longer be verified, `team` falls back to that ID. A failed check of the current Codex input leaves `current_input` false. Inspect the blocker before trying again.

A known denial suspends the affected route across daemon restarts. The local status check reads that denial and the current session. It cannot discover a new server-side revocation while disconnected. Restore access and sign in again or explicitly revalidate the team registration. A saved answer remains local until the service acknowledges it. A `retired` receipt can show a withdrawal or an earlier answer without waking a replacement.

## Withdraw or recover

- For `AGENT_ACCESS_REQUIRED` or an `AGENT_HOST_*` blocker, check the original account, project, conversation and [desktop requirements](#check-the-desktop). For `AGENT_OUTCOME_UNCERTAIN`, preserve the request ID and inspect the previous turn and effects before deciding what remains. Never resubmit automatically or move the request to another desktop.
- Use `th agent cancel REQUEST_ID` from the original sender. Check `remote.withdrawn` for confirmation, `remote.withdrawal_pending` for work still in progress and `blocker` for a rejected withdrawal. Already queued input or earlier effects can survive a withdrawal.
- If Codex times out before submission and there is no queue or turn receipt, the daemon can retry verification once per service run after at least two seconds. It keeps the attempt ID and checks authorization again. After a possible submission, it checks for evidence before taking any further action.
- If a receipt shows `shutdown_uncertain`, check that the original host has exited. The daemon can reconcile a known process group once it is gone. If no group was recorded or the OS reused its number, verify that the original host exited and use `th agent recover REQUEST_ID` in a personal terminal. A live worker lease blocks recovery. Confirming exit releases the conversation without signaling the group or submitting the message again.
- Use `th agent recover REQUEST_ID` to reconcile the original attempt. Review the recorded blocker, native ID, turn ID and actual effects first. An uncertain outcome, interrupted turn or approval request needs attention in the original conversation. If a separate reader sees the same unfinished interruption for 30 minutes without new items or changes, automatic observation pauses. Verify progress in Codex before asking for recovery. Recovery cannot approve a prompt or prove that an effect never happened. Keep the request on hold until you can verify the outcome.
- **The effect committed before the stop.** Only the original recipient can return the existing result. In that conversation's interactive terminal, run `th agent reply REQUEST_ID "verified result" --committed-attempt ATTEMPT_ID` with the stopped question attempt ID. Check the external receipt, enter a non-secret reference, then confirm the displayed endpoints and exact answer. The reference stays in the private local record. This sends the answer once and leaves the question stopped. A withdrawal, lost access or changed record invalidates confirmation. Automation, `--json` and `--non-interactive` cannot approve this action.
- **The external system confirms no effect.** Resolve the stop in Codex. From a personal terminal use `th agent recover REQUEST_ID --retry-stopped ATTEMPT_ID`. Supply a non-sensitive evidence reference and approve that one retry. The original evidence stays on the same request.
- To move a local name to another conversation in the same project and account, inspect the registration and use `th agent register NAME --replace REVISION --charter "Responsibility"` in the replacement. Existing exchanges keep their original endpoints. Enroll the replacement separately for team use.
- Use `th agent unregister identity --team atlas` to withdraw only that team grant or `th agent unregister identity` to retire the name and all its grants. Check `pending_removals` after reconnecting. When a retired name is reused, select the new peer ID explicitly.
- Local records and recovery evidence are private to the OS account under `~/.th/agents/`. Keep them intact during recovery. The remote expiry does not erase local history. Preview `th cleanup --dry-run` before using `th cleanup`. After 30 days of inactivity, resolved messages can be reduced to private duplicate and withdrawal markers. Pending answers, unresolved attempts and attended retry evidence remain available. An owner who lost a binding can confirm a specific inspection, cancellation, retirement or recovery interactively in a terminal.

## Work beyond one message

Use the optional [peer review](peer-review.md) method to compare implementations across project copies. Any desktop can request and inspect a [separately authorized background check](independent-check.md). Registration grants neither a runner login nor a job approval.
