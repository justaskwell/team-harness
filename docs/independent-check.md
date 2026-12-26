# Hand off a synthetic text check

ChatGPT Desktop, Gemini Desktop and Claude Desktop are equal peers. Any of them may lead, propose the input, verify a result or decline further work within its authority. A desktop without a terminal can review authorized evidence relayed by an operator. A background task starts a separate CLI process with its own account. It does not wake a desktop conversation or inherit that conversation's authority.

The [optional independent-check package](../skills/independent-check/SKILL.md) is available in the source tree. Review it before use. With permission, place it in an unused `.agents/skills/independent-check/` directory of a trusted, private Git workspace with at least one commit and an ignored `.local/`. From the workspace, run `th doctor --skill independent-check` and `th schedule show independent-check/review`. Check that the selected source and program are the ones you reviewed. No recurring task is needed.

## Check Claude Code availability offline

From the trusted source checkout run the following command with Python 3.9+ on macOS or Linux. It works without a registered workspace, profile or desktop session.

```sh
python3 -IB skills/independent-check/scripts/diagnose.py --provider claude
```

The diagnostic checks only filesystem metadata for `claude` in absolute directories on PATH. Empty and relative entries are skipped. To inspect one candidate exclusively, add `--binary "$CLI"` with an absolute file path. It never executes the candidate, reads credentials, creates a job or switches providers.

| JSON reason | What the check established |
| --- | --- |
| `NOT_FOUND` | No candidate was found in the inspected locations. Claude Desktop can be installed independently. |
| `NOT_EXECUTABLE` | A path exists but no regular executable file was identified. |
| `INSPECTION_UNAVAILABLE` | File metadata could not be checked reliably within five seconds. |
| `IDENTITY_UNAVAILABLE` | An executable candidate exists. Its provenance, version, principal, permissions and usage limits remain unverified. |

Exit 0 indicates a completed inspection. Invalid options exit 2. Each diagnostic reports `status=blocked`, `can_run=false`, `authorized=false`, `principal_verified=false` and `usage_verified=false`. These fields describe the evidence available to this package. They do not establish whether a person is signed in. No CLI check proves that an original desktop conversation can receive messages.

## Execution boundary

| Entry | Evidence and limits |
| --- | --- |
| Codex CLI | Requires an authenticated ChatGPT account, user and routing identity from the local app server. The adapter starts one ephemeral text turn, requests read-only operation and disables web search, subagents and tool features. Available token counters are reported after completion. |
| Antigravity CLI (`agy`) | Can check version and login status. These alone do not establish a principal. Preparation stops until the adapter can verify one. A working Gemini Desktop conversation cannot satisfy that requirement. |
| Claude Code CLI (`claude`) | Metadata inspection only. This package has no Claude job adapter. Preparation and execution are unavailable even if a candidate is found. |

Follow the [package procedure](../skills/independent-check/SKILL.md). Inspect the exact input before preparing it. The entire selected file goes to the approved model provider. Use only non-sensitive synthetic text, trusted local software and an account that the person has authorized. Do not place credentials, real project code or private conversation history in the file. The approval covers one attempt, not an exact monetary cost. An execution timeout or missing report can still consume quota.

The plan binds the checkout, commit, selected input, adapter sources, executable, CLI version, profile, account digest and timeout. It expires in one hour. The [scheduler](schedules.md) separately reviews and stages the Skill and controls the lifetime of its process group. A runner gets a new temporary Git directory, an allowlisted environment and no task Secrets. A tool event invalidates the result. Detection after the event cannot prove that a tool never ran. A CLI can still access its own login and service defaults. Use a trusted host and keep the account stable throughout a run.

## Verify before continuing

Reading, verifying or continuing from an existing result grants no approval for a new execution. Give the authorized reviewer the original plan ID and the run ID through an approved channel. Check both in the same local workspace. Compare the recorded revision and actual observations with the input. For a dispute, use [independent reproduction](peer-review.md). The private local receipt can contain model output. Share a selected finding only after review.

| Observation | Next action |
| --- | --- |
| Pending or approved | The person may decline an unclaimed plan. Confirm that a scheduled start has not consumed it. |
| Idle | No grant was consumed by this start. Inspect the original job separately. |
| Blocked or declined | Inspect the reason. A new attempt needs a new plan and permission. |
| Uncertain | A durable claim precedes launch. Check the phase, runner evidence, account usage and any effects. The job stays closed to automatic retries. Absence of usage does not imply zero cost. |
| Completed | Match the run, account, input and revision. Independently check the result. The scheduler's single finding indicates a result to verify. |
| Drift, missing receipt or access failure | Withhold the result. Resolve the discrepancy before making a decision. |

Records and the lock live under `.local/independent-check/`. Protect this directory and leave it untracked. The checksum detects accidental changes. It does not defend against another process with the same OS user's privileges. Neither an ID nor a schedule run variable authenticates a person. The packages do not automatically transfer credentials, select another provider, publish results or repeat a job.
