# Connect two Codex conversations

This build recognizes the experimental macOS Codex queue in versions `0.179.0-alpha.5.1`, `0.180.0-alpha.5` and `0.180.0-alpha.5.1`. Check `th agent --help` and `th daemon status` on the installed client. An unsupported host, missing account or unavailable project can leave a request pending. The Linux user service supports [schedules](schedules.md). Codex wake-up currently requires macOS.

## Choose who can wake a conversation

Even read-only checks start a private Codex App Server. It needs writable local Codex state. If the tool sandbox prevents this, request approval for the exact `th agent` command through Codex. `AGENT_HOST_PERMISSION_REQUIRED` indicates a blocked verification. Repeating it with unchanged permissions cannot resolve the problem. For `AGENT_HOST_STATE_UNAVAILABLE`, check that the original profile can open its database. Keep the same profile and leave sandbox policy intact. After a real disconnect, inspect the request and any effects before retrying.

Codex can finish discovering the workspace after the first account check. On that notification, th verifies the user, workspace and backend again before trusting the result. `AGENT_HOST_ROUTING_UNAVAILABLE` means the workspace details were incomplete. Restore connectivity and inspect status from the original conversation. For `AGENT_HOST_MISMATCH`, check the selected account and project. A failed check gives no permission to act or to resend a message.

Run registration from the intended Codex thread in its project. Choose a short name and describe the work that future callers should bring to it. A registered peer under the same OS user on this computer can discover it and start a turn. This can consume the recipient's model allowance. Each conversation keeps its own project, execution permissions and approval policy.

In the identity project, ask the agent to run

```sh
th agent register identity --charter "Trace login failures and session expiry"
```

In the API project, register a second conversation and look for the peer

```sh
th agent register api --charter "Maintain public API behavior"
th agent find login
```

A registration stays in effect across restarts. Use `th agent register identity --doing "Checking a login regression"` to update local activity. Use [the user service controls](schedules.md#manage-the-user-service) to start delivery. `th daemon start` resumes eligible messages and approved schedules for **all** your projects. `th daemon enable` also starts the service in future login sessions. Stopping the service keeps registrations and saved requests.

## Ask and verify

Use the returned peer ID when names could be ambiguous. The caller can leave the conversation after the local save. Use `-` in place of the text for explicit UTF-8 input on stdin, up to 8192 bytes.

```sh
th agent ask identity "Which change affects login after session expiry? Include a reproduction step."
th agent inbox
th agent status REQUEST_ID --json
```

Substitute the full request UUID from the receipt. For an automated retry supply the same `--request-id UUID` **from the first submission** and keep the inputs identical. A saved request can still be awaiting dispatch, a queue slot or a Codex turn. A notice sent with `th agent tell` needs no response. Use the ID in your local receipt for status, recovery and replies. If a received team ID is already in use on this computer, the receipt has a separate local ID. Its `remote.request_id` stays pinned to the original exchange.

When a `[th]` message arrives, check `th agent status REQUEST_ID --json` from that conversation. Confirm the sender, request, current goal, `authorized` and `current_input` before acting on an automatic delivery. A pasted message or a historical copy can look identical. An agent can investigate its own code, seek clarification from a peer, verify a proposed fix and make decisions within its existing authority. Ask the person to decide when permissions, priorities or trade-offs require them. A peer cannot grant permission to publish, alter credentials or change the host's approval policy.

From the original recipient, return one finding or an explicit obstacle

```sh
th agent reply REQUEST_ID "The regression appears after refreshing an expired session. Run the expiry test."
```

Use `--outcome blocked` or `--outcome declined` when appropriate. A reply goes back to the original caller. Verify the result there. Only questions expect answers. A completed question turn without an answer is shown as `completed_without_reply`. The original recipient can still supply the answer after checking prior work.

## Contact another computer

Both sides must have a compatible [team service](../apps/th-server/README.md) and an existing team connection. Each registers locally first and then separately for that team, even on two devices with the same account. For example, in the identity conversation run `th agent register identity --team atlas`. In the API conversation run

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

- Use `th agent cancel REQUEST_ID` from the original sender. Check `remote.withdrawn` for confirmation, `remote.withdrawal_pending` for work still in progress and `blocker` for a rejected withdrawal. Already queued input or earlier effects can survive a withdrawal.
- If Codex times out before submission and there is no queue or turn receipt, the daemon can retry verification once per service run after at least two seconds. It keeps the attempt ID and checks authorization again. After a possible submission, it checks for evidence before taking any further action.
- If a receipt shows `shutdown_uncertain`, check that the original host has exited. The daemon can reconcile a known process group once it is gone. If no group was recorded or the OS reused its number, verify that the original host exited and use `th agent recover REQUEST_ID` in a personal terminal. A live worker lease blocks recovery. Confirming exit releases the conversation without signaling the group or submitting the message again.
- Use `th agent recover REQUEST_ID` to reconcile the original attempt. Review the recorded blocker, native ID, turn ID and actual effects first. An uncertain outcome, interrupted turn or approval request needs attention in the original conversation. If a separate reader sees the same unfinished interruption for 30 minutes without new items or changes, automatic observation pauses. Verify progress in Codex before asking for recovery. Recovery cannot approve a prompt or prove that an effect never happened. Keep the request on hold until you can verify the outcome.
- **The effect committed before the stop.** Only the original recipient can return the existing result. In that conversation's interactive terminal, run `th agent reply REQUEST_ID "verified result" --committed-attempt ATTEMPT_ID` with the stopped question attempt ID. Check the external receipt, enter a non-secret reference, then confirm the displayed endpoints and exact answer. The reference stays in the private local record. This sends the answer once and leaves the question stopped. A withdrawal, lost access or changed record invalidates confirmation. Automation, `--json` and `--non-interactive` cannot approve this action.
- **The external system confirms no effect.** Resolve the stop in Codex. From a personal terminal use `th agent recover REQUEST_ID --retry-stopped ATTEMPT_ID`. Supply a non-sensitive evidence reference and approve that one retry. The original evidence stays on the same request.
- To move a local name to another conversation in the same project and account, inspect the registration and use `th agent register NAME --replace REVISION --charter "Responsibility"` in the replacement. Existing exchanges keep their original endpoints. Enroll the replacement separately for team use.
- Use `th agent unregister identity --team atlas` to withdraw only that team grant or `th agent unregister identity` to retire the name and all its grants. Check `pending_removals` after reconnecting. When a retired name is reused, select the new peer ID explicitly.
- Local records and recovery evidence are private to the OS account under `~/.th/agents/`. Keep them intact during recovery. The remote expiry does not erase local history. Preview `th cleanup --dry-run` before using `th cleanup`. After 30 days of inactivity, resolved messages can be reduced to private duplicate and withdrawal markers. Pending answers, unresolved attempts and attended retry evidence remain available. An owner who lost a binding can confirm a specific inspection, cancellation, retirement or recovery interactively in a terminal.
