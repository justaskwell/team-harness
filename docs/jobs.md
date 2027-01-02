# Private background text jobs

Use `th job` to hand one bounded text review to the local user service. Use [a desktop peer](agents.md) when the original conversation must do the work. A blocked peer never becomes a job automatically. A job grants no project tools, team delivery or publishing permission.

## Check the route

Run `th job routes --json` outside or inside a workspace. This offline report describes the build. Check `th agent capabilities --json` separately for desktop operations and [quiet inspection](agents.md#require-a-quiet-desktop).

- The experimental macOS job route uses the signed Codex executable with protocol build 0.180.0-alpha.5.1. It checks the local ChatGPT subscription, account routing, current allowance, model, executable and configuration. No automatic substitution is available.
- For one live Claude Code session, select [Remote Control](#claude-remote-control). The original CLI executes, the daemon supervises it and Claude Desktop can display and direct the work. The separate project reader below cannot control the session.
- Antigravity CLI authentication and Gemini Desktop extension delivery require separate qualification. Gemini project navigation can affect the foreground.

Use a registered workspace and a matching user daemon with job support. The older daemon cannot accept these jobs. Jobs stay in the local OS user's private storage, including when the checkout belongs to a team. Processes running as this user with unrestricted file access share that trust boundary.

## Prepare a Codex request

For each new task generate one lowercase, non-nil UUID. On macOS use `uuidgen | tr '[:upper:]' '[:lower:]'` for job and correction IDs. Keep that ID while checking or confirming the same input. Put a JSON object in a private file outside shared content. Replace the paths with absolute canonical paths to the actual client and its private profile. No API keys, shell commands, team Secrets or unrelated project data belong in this input.

```json
{
  "request_id": "533ee100-961d-4023-9cf4-c76b3397f1de",
  "provider": "codex",
  "binary": "/absolute/path/to/codex",
  "profile": "/absolute/path/to/private/profile",
  "goal": "Trace the displayed prices for zero, 1299 and null. Separate defects from unresolved rules.",
  "material": "A zero cent price is valid. The change uses cents ? (cents / 100).toFixed(2) : '--'.",
  "timeout": 120,
  "history": "temporary"
}
```

From that workspace, check the input first. The second command checks provider eligibility and stores a review. Neither command starts a model turn.

```sh
th job submit --dry-run --json < request.json
th job submit --review --json < request.json
```

Inspect the exact input, model, account fingerprint, workspace, audience and effects in the plan. The client sends the supplied text from a fresh scratch directory. It does not pass the project tree to the worker. Runtime services can maintain their own state. Pick the history policy before approval.

- `temporary` is the default. The runtime must acknowledge an ephemeral thread with an isolated, empty dynamic tool list. The local receipt still contains the supplied text and returned answer.
- `native` also retains the original session and its empty working directory. Host context such as the date and time zone can be included. The host can expose a question tool. An unexpected request stops automatic handling. TH grants no permission or answer.

The optional `reader_revision` field names one current local Claude Code registration in this workspace. [Read-only project access](agents.md) begins when confirmation queues the job and expires one hour after review. A preview, a saved review or a cancellation before confirmation does not grant access. Results can quote the input. The project tool `th_peer_job` needs a direct user request, `job_id` and `action` equal to `status` or `result`. A replacement registration gets no inherited access. If the entire encoded tool response exceeds 64 KiB, inspect the result locally with the CLI. The reader cannot list jobs, confirm, cancel or take control through this tool.

## Claude Remote Control

This experimental macOS route requires the signed Claude Code 2.1.358 executable, a separate signed-in first-party Pro or Max profile, and a private empty local Git project already trusted in that profile. Use the canonical absolute path to the executable itself. Choose an absolute ASCII project path of at most 200 bytes without colons or control characters. Keep the project and profile directories private (0700). The project must have only a new, local `.git` with no remote or checkout. Use a dedicated profile without settings overrides or redirected history. Complete sign-in, trust and any device verification yourself.

From the registered workspace, prepare a new UUID and a private request file. The empty project is separate from the registered workspace.

```json
{
  "request_id": "0f45be83-f973-4957-888b-9158dd22e10a",
  "provider": "claude",
  "binary": "/absolute/path/to/claude",
  "profile": "/absolute/path/to/private/claude-config",
  "history": "native",
  "goal": "Check a sample hotel quote.",
  "material": "Three nights at 1870 cents plus 145 cents tax each. Give the total in cents.",
  "timeout": 300,
  "remote_control": {
    "sync": true,
    "project": "/absolute/path/to/private/empty-project",
    "max_turns": 2,
    "wait_for_start": true
  }
}
```

The `remote_control` object is required for Claude. Setting the provider alone grants no route. Review with the same `--dry-run` and `--review` commands above. Confirmation consents to Anthropic synchronizing conversation text and project metadata with authorized devices on the selected account. A connected device can issue input. Native history and provider retention survive local cleanup. The optional Codex reader is unavailable on this route.

- The initial input is `goal`, one space and `material`. Use one printable line of at most 1200 UTF-8 bytes, without leading or trailing whitespace, a leading slash or exclamation mark, or a trailing backslash. The same text rules apply to corrections.
- Allow 30–900 seconds including worker startup. Set `max_turns` from 1 to 8. The threshold counts the initial message, interrupted turns and native follow-ups. Reserve a second turn for a correction. The worker closes after the final turn settles. With turns remaining it stays available until cancellation or timeout. The threshold cannot prevent a simultaneous remote input or set a billing cap.
- Use `th job open "$JOB_ID" --verify --json` during execution. It returns the session title and digest of the native remote reference after checking the local binding. In Claude Desktop Code, locate this live session on the same account. The title helps locate it. For an exact match compare the SHA-256 of the final session component in the native address, without a newline, with `native.remote_digest`. Never share this address. TH does not open Desktop, verify a connected viewer or take keyboard focus.
- By default, the worker submits the reviewed input after connecting. Opening Desktop later can miss the live stream. With `wait_for_start` enabled as above, wait for phase `ready`, verify and select the live session in Desktop, then run `th job start "$JOB_ID" --json` from the registered workspace. It submits only the frozen first input. Repeating start does not create another turn. The timeout includes this wait. Keep the composer empty until the first turn starts. TH cannot verify the presence of a viewer.
- Desktop Send can queue a new turn behind the current response. To interrupt first, use Desktop Stop or `th job stop "$JOB_ID" --turn 1`. Read `th job status "$JOB_ID" --json`. Wait for the target in `remote_control.interrupted`, phase `interrupted` and an empty queue. An answer can finish first. Inspect partial effects before changing the instruction.
- After an interruption or answer, choose one input surface. Send the correction in Desktop, or use the command below with a fresh correction UUID and the observed turn number. Reuse that UUID only to check the same request. The receipt first records the request. A false `correction_pending` alone cannot prove delivery. After a lost response, inspect status and the original history. For a duplicate check keep the same UUID, turn and exact text. Verify the next turn and actual answer before relying on it.

```sh
printf '%s\n' '{"text":"Use four nights and waive one night of tax. Return only the new total in cents."}' |
  th job correct "$JOB_ID" --turn 1 --request-id "$CORRECTION_ID" --json
```

An interrupted generation cannot be resumed. The CLI retains execution even after a Desktop message. `job cancel` ends supervision and cannot undo provider effects. Check the final receipt and original history on interruption, timeout or loss of the worker. TH never replays an uncertain input. A completed receipt contains the final answer and available usage for that answer. Device prompts, selecting a session and provider notifications are outside the background worker's control.

## Confirm and inspect

Only after approval use the exact `confirm_command` from the saved review. A Codex confirmation authorizes at most one model turn. Claude confirmation covers a single synchronized session with a specified turn threshold. A quota observation cannot reserve usage or provide a hard spending cap. If a hard limit is required, leave the job unconfirmed.

```sh
th job submit --confirm "$REVIEW_ID" --json
th job list --json
th job status "$JOB_ID" --json
th job result "$JOB_ID" --json
```

Use the original request UUID for `JOB_ID`. Local status and result reads do not invoke the provider. The observation time belongs to the receipt. A reported result includes its digest and available usage. A completed turn still requires an independent check of the findings, coverage and unresolved questions. Keep the submitted material to verify the input digest.

| Observation | Next action |
| --- | --- |
| Reviewed or queued | Check the service. If admission is pending, confirm only the same unexpired review. One job runs at a time. A queued receipt does not promise automatic dispatch. |
| Running | Wait or request cancellation. Closing the submitting CLI leaves the admitted attempt with the service. |
| Cancelling | Wait for the outcome. A completed response can win the race. |
| Blocked or cancelled | Inspect the reason and any earlier effects. The old approval cannot restart terminal work. |
| Uncertain | Inspect the original receipt and provider. No automatic retry. Preserve the evidence through service restarts. |

Use `th job cancel "$JOB_ID"` to request termination of the entire job. To interrupt just one Claude turn, use `th job stop` instead. A worker that lost contact after submission may already have used quota. An interrupt acknowledgment alone cannot prove that the turn stopped.

## Return to a saved Codex session

`th job open "$JOB_ID"` prints local recovery information. For a completed native job, `th job open "$JOB_ID" --verify --json` also checks the original profile, account, session, working directory, first input and result, most recent turn state and pending queue. The verified response includes `native.review_completed_at`, the original provider turn completion in Unix seconds. A later follow-up, local receipt save or verification time cannot establish when the original work finished. This check may contact the provider. It does not launch a desktop, start a turn, resume a thread or grant control. If the private reader reports `notLoaded`, activity in another client is unknown.

Open the exact link in the original profile only when you want to continue. Check the target and any outstanding activity there. A copy, a different profile or a matching title cannot substitute for the original. Later conversation turns leave the first job receipt unchanged.
