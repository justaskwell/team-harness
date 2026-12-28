---
name: independent-check
description: Check CLI availability offline, prepare or cancel a separately authorized synthetic text check, or verify and continue a private result from ChatGPT Desktop, Gemini Desktop or Claude Desktop. Use for a distinct background job only.
metadata:
  th-tools: python3 git
  th-files: scripts/job.py scripts/runners.py scripts/diagnose.py
---

# Independent check

Any of the three desktops can request, decline, review or continue a check. The person selects the provider and grants one attempt independently of a conversation or schedule. Never turn a stopped or unavailable conversation into a job. A desktop without a terminal can review authorized evidence relayed by an operator.

## Choose the check

Use Python 3.9+ on macOS or Linux. Resolve `SKILL_DIR` to the absolute directory containing this trusted Skill. From the task directory set `JOB="$SKILL_DIR/scripts/job.py"`. Choose `PROVIDER` explicitly from `codex`, `claude` and `agy`.

For availability alone, run the [metadata diagnostic](scripts/diagnose.py). It looks in absolute PATH entries or takes one explicit `--binary "$CLI"`. It never runs the program, accesses a profile or grants permission.

```sh
python3 -IB "$SKILL_DIR/scripts/diagnose.py" --provider "$PROVIDER"
```

Only after the person authorizes checking the CLI account, set `CLI` to a trusted absolute executable path and `PROFILE` to its separate, owner-only directory outside the workspace. Use a Codex home, Claude configuration directory or isolated Antigravity home respectively. On macOS keep the OS user's login home available to the system Keychain. Use a separate private `CLAUDE_CONFIG_DIR` for Claude Code login and the same directory for `--profile`. Never copy desktop credentials. The following command invokes the provider's status interface. It can access the provider service. It never starts a model or signs the user in.

```sh
python3 -IB "$JOB" probe --provider "$PROVIDER" --binary "$CLI" --profile "$PROFILE"
```

Codex requires a verified ChatGPT account and route. Claude requires a separate first-party Claude Code login with a matching configuration directory, organization and user. Antigravity login status lacks a verified principal and its execution remains blocked. A new provider always needs a fresh selection and grant. Add `--require-quota` to both probe and prepare when authorized to check for available quota. Only Codex supports verified windows here. A window can change during a run. If a hard monetary ceiling is required, stop. All adapters reject `--max-usd`.

## Prepare one job

Use a trusted private Git workspace with an existing commit and an ignored, untracked `.local/`. Choose a reviewed UTF-8 synthetic case up to 16 KiB. The whole selected file goes to the model provider. Keep credentials, real code, project history and personal data out. Set `ROOT` to the absolute workspace root, `REQUESTER` to `chatgpt`, `gemini`, `claude` or `operator`, and run

```sh
python3 -IB "$JOB" --root "$ROOT" prepare --requester "$REQUESTER" --provider "$PROVIDER" --binary "$CLI" --profile "$PROFILE" --input case.txt --timeout 120
python3 -IB "$JOB" --root "$ROOT" inspect --id "$ID"
```

Use the returned plan ID for `ID`. Verify the actual case, its digest, checkout revision, runner, profile, principal digest, usage terms and timeout with the person. The plan expires one hour after preparation. Use `decline --id "$ID"` to close a pending or approved job before it starts. An existing schedule may consume an approval immediately. With explicit permission for that exact plan, run

```sh
python3 -IB "$JOB" --root "$ROOT" approve --id "$ID"
```

For a separately authorized start, from the registered workspace use `th schedule run independent-check/review --review --json`. Inspect the schedule review and, if approved, run `th schedule run --confirm "$REVIEW_ID" --json`. Leave recurring starts and Secrets disabled unless separately authorized. The scheduler owns the process group. Never fabricate its run variables.

## Stop or verify

Read the active receipt with `inspect`. To request cancellation of the exact active attempt, run the following with its recorded `RUN_ID`.

```sh
python3 -IB "$JOB" --root "$ROOT" cancel --id "$ID" --run-id "$RUN_ID"
```

A cancellation request can race completion. Check the private receipt and `th schedule logs independent-check/review --json`. An uncertain attempt may have consumed quota or produced an effect. Do not repeat it. Missing counters mean unmeasured usage.

For an authorized exchange in this same workspace, compare the original plan and actual schedule run. Use `handoff` for a summary without the answer, account digest, credentials or executable paths. Set `REV` from the approved plan, `HASH` from the expected result digest and `REVIEWER` to the reviewing desktop or operator.

```sh
python3 -IB "$JOB" --root "$ROOT" handoff --id "$ID" --run-id "$RUN_ID"
python3 -IB "$JOB" --root "$ROOT" verify --id "$ID" --run-id "$RUN_ID" --revision "$REV" --result-sha256 "$HASH" --reviewer "$REVIEWER"
```

These operations run offline. Requester and reviewer labels are descriptive. They cannot authenticate a desktop. A verified receipt still needs an independent check of the untrusted answer against the original case. Return a finding or disagreement through the approved channel and continue only within the current person's authorization. No result grants another execution.
