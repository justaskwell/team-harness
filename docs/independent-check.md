# Hand off a synthetic text check

Any of ChatGPT Desktop, Gemini Desktop and Claude Desktop can ask for a check, inspect a result, dispute it or continue the task. The person chooses a separate CLI account and authorizes a specific input. A blocked conversation stays blocked. Nothing here wakes a desktop, inherits its grants or starts another runner automatically.

## Set up a private workspace

Review the [optional independent-check package](../skills/independent-check/SKILL.md). With permission, place the entire package in an unused `.agents/skills/independent-check/` directory of a trusted private Git workspace with a commit and an ignored, untracked `.local/`. From the workspace, run `th doctor --skill independent-check` and `th schedule show independent-check/review`. Check that the selected source and program match the reviewed package. Keep the CLI profile outside the workspace, owned by this OS user with mode `0700`. Provide a scratch directory outside both. Use Python 3.9+ and Git on macOS or Linux.

For a file-only check, run the following from the source checkout. Select `codex`, `claude` or `agy` and optionally supply an absolute `--binary` path.

```sh
python3 -IB skills/independent-check/scripts/diagnose.py --provider claude
```

This diagnostic skips empty and relative PATH entries. It never executes a candidate or opens a login. Exit 0 means the inspection completed. The reason distinguishes `NOT_FOUND`, `NOT_EXECUTABLE`, `INSPECTION_UNAVAILABLE` and `IDENTITY_UNAVAILABLE`. Every diagnostic reports `can_run=false`.

## Decide whether to run

The [package instructions](../skills/independent-check/SKILL.md) cover the separate account probe, exact plan approval, [scheduler](schedules.md) review, cancellation and offline return. Status checks invoke the selected CLI and can contact its service. Never copy a desktop login. Keep profiles and the executable under local control, with no unreviewed hooks, plugins, shared caches or managed extensions.

| Selected CLI | Evidence required before an attempt | Execution boundary |
| --- | --- | --- |
| Codex | Local App Server account type ChatGPT, user, ChatGPT workspace, backend origin and version. Optional [rate limit windows](https://developers.openai.com/codex/app-server/) must show remaining capacity when requested. | One [ephemeral text turn](https://developers.openai.com/codex/noninteractive/) in read-only mode, with web search, subagents and tool features disabled. |
| Claude Code | A first-party `claude.ai` CLI login with organization and email, exact configuration directory and a recognized version. Unknown, helper, API key and third-party identities block the job. | [Print mode](https://code.claude.com/docs/en/headless) with [restricted and safe modes](https://code.claude.com/docs/en/cli-reference), one turn, no built-in or MCP tools, no permission prompts or resumable session. The reported initialization and result must confirm the constraints. |
| Antigravity (`agy`) | [Login status](https://antigravity.google/docs/cli/reference/) can establish whether the CLI reports a login. [Quota inspection](https://antigravity.google/docs/cli/commands/usage/) can show that a report exists. Neither establishes the approved principal here. | Blocked before any model launch. [Plan mode and the terminal sandbox](https://antigravity.google/docs/cli/headless/) alone cannot enforce an empty tool set. The event parser is covered by offline fixtures only. |

On macOS, Claude Code needs the OS account's home to locate its login Keychain. Set `CLAUDE_CONFIG_DIR` to a separate private directory for the approved CLI login. Select this directory as the profile. The launcher derives the login home from the OS and rejects both that directory and the default `.claude` directory, including filesystem aliases. It checks the returned config directory, provider and account before execution. The CLI may ask for native Keychain access. Stop if the account or approval is unclear.

The one-hour plan binds the checkout, commit, exact input digest, provider, executable digest, adapter sources, version, profile, account digest and a 1–180 second execution timeout. Review the whole synthetic input before sharing it. Each job gets a fresh temporary Git directory and an allowlisted environment. A tool event invalidates the result. Event checks alone cannot prove a tool never ran. The scheduler separately reviews the staged Skill and owns process-group cleanup.

The grant covers one attempt. The quota probe is optional and can contact a provider. When requested, preparation, approval and execution each require fresh evidence. Quota snapshots can change and reserve nothing. All providers reject a hard monetary limit. Claude's reported dollar figures are estimates and the package records only observed token counts. `accounting` is `measured` when input and output counters are present, `partial` for incomplete counters and `unmeasured` when none were supplied. A failed or cancelled attempt may still consume allowance.

## Return to the original task

Use the original plan ID and the exact schedule run ID. Relay only a reviewed summary within the authorized audience. The receiving desktop checks the expected revision and result digest against the same private workspace, then independently checks the answer before acting. For a dispute use [independent reproduction](peer-review.md). A desktop without a terminal can review approved material through an authorized operator.

| Observation | Next action |
| --- | --- |
| Pending or approved | Decline before claim if permission is withdrawn. A scheduled start can consume the approved plan immediately. |
| Idle | No approved plan was claimed by this start. Inspect the original ID. |
| Blocked or declined | Check the reason. A new attempt requires a new plan and permission. |
| Preflight | The scheduler has claimed the plan and recorded its run ID before checking identity and quota. Use `cancel --id "$ID" --run-id "$RUN_ID"` to stop that check. A cancellation observed during preflight closes the grant as blocked without starting a model. |
| Cancellation requested | Inspect the exact run again. Cancellation is cooperative and can race completion. A crash during preflight or execution leaves the claim closed to later starts. |
| Uncertain | A durable claim precedes launch. Check the recorded phase, exit status, service logs, provider usage and any effects. The job stays closed to automatic retries. |
| Completed | Compare the run ID with the scheduler logs. `handoff` omits the answer and private identity. `verify` checks the local receipt and returns the answer. Both grant no execution authority. |
| Drift or a missing receipt | Withhold the answer and reconcile the discrepancy before continuing. |

Keep the records, cancellation requests and lock under `.local/independent-check/` private. Checksums detect accidental changes. They provide no protection against another process with the same OS privileges. Requester and reviewer labels describe the exchange. Neither a label, a receipt nor a run variable proves a person's identity.
