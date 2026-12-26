# Hand off a synthetic text check

ChatGPT and Gemini Desktop have the same role choices. Either desktop can propose the input, verify a result or decline further work. A background task starts a separate CLI process with its own account. It does not wake a desktop conversation or inherit that conversation's authority.

The [optional independent-check package](../skills/independent-check/SKILL.md) is available in the source tree. Review it before use. With permission, place it in an unused `.agents/skills/independent-check/` directory of a trusted, private Git workspace with at least one commit and an ignored `.local/`. From the workspace, run `th doctor --skill independent-check` and `th schedule show independent-check/review`. Check that the selected source and program are the ones you reviewed. No recurring task is needed.

## Execution boundary

| Entry | Evidence and limits |
| --- | --- |
| Codex CLI | Requires an authenticated ChatGPT account, user and routing identity from the local app server. The adapter starts one ephemeral text turn, requests read-only operation and disables web search, subagents and tool features. Available token counters are reported after completion. |
| Antigravity CLI (`agy`) | Can check version and login status. These alone do not establish a principal. Preparation stops until the adapter can verify one. A working Gemini Desktop conversation cannot satisfy that requirement. |

Follow the [package procedure](../skills/independent-check/SKILL.md). Inspect the exact input before preparing it. The entire selected file goes to the approved model provider. Use only non-sensitive synthetic text, trusted local software and an account that the person has authorized. Do not place credentials, real project code or private conversation history in the file. The approval covers one attempt, not an exact monetary cost. An execution timeout or missing report can still consume quota.

The plan binds the checkout, commit, selected input, adapter sources, executable, CLI version, profile, account digest and timeout. It expires in one hour. The [scheduler](schedules.md) separately reviews and stages the Skill and controls the lifetime of its process group. A runner gets a new temporary Git directory, an allowlisted environment and no task Secrets. A tool event invalidates the result. Detection after the event cannot prove that a tool never ran. A CLI can still access its own login and service defaults. Use a trusted host and keep the account stable throughout a run.

## Verify before continuing

Give the authorized reviewer the original plan ID and the run ID through an approved channel. Check both in the same local workspace. Compare the recorded revision and actual observations with the input. For a dispute, use [independent reproduction](peer-review.md). The private local receipt can contain model output. Share a selected finding only after review.

| Observation | Next action |
| --- | --- |
| Pending or approved | The person may decline an unclaimed plan. Confirm that a scheduled start has not consumed it. |
| Idle | No grant was consumed by this start. Inspect the original job separately. |
| Blocked or declined | Inspect the reason. A new attempt needs a new plan and permission. |
| Uncertain | A durable claim precedes launch. Check the phase, runner evidence, account usage and any effects. The job stays closed to automatic retries. Absence of usage does not imply zero cost. |
| Completed | Match the run, account, input and revision. Independently check the result. The scheduler's single finding indicates a result to verify. |
| Drift, missing receipt or access failure | Withhold the result. Resolve the discrepancy before making a decision. |

Records and the lock live under `.local/independent-check/`. Protect this directory and leave it untracked. The checksum detects accidental changes. It does not defend against another process with the same OS user's privileges. Neither an ID nor a schedule run variable authenticates a person. The packages do not automatically transfer credentials, select another provider, publish results or repeat a job.
