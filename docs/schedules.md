# Run a local check on a schedule

Run `th schedule list` in your macOS or Linux workspace. For a task named `health`, use `th schedule run health` to try it once or `th schedule enable health` to repeat it at its saved times.

## Try a personal task

In a terminal, open the workspace and run the following commands. Review execution when prompted.

```sh
th schedule add worktree --cron '0 9 * * 1-5' -- git status --short
th schedule run worktree
```

The task starts disabled. The one-time run checks whether Git completed successfully. The CLI discards raw child output. A successful check can return a findings count and a short local summary as described below.

To repeat the check at 09:00 on weekdays, run `th schedule enable worktree`. Check the next run and last result with `th schedule status worktree`. Stop future runs with `th schedule disable worktree`.

To change timing or timeout, enable it again with a local override such as `th schedule enable worktree --cron '30 8 * * 1-5' --timeout 60`.

A user LaunchAgent on macOS or a systemd user timer on Linux starts a short-lived worker. No editor session is required. The user scheduler must be available. Expect at most one catch-up when the system supplies a wake event. Powered-off and logged-out machines can miss runs. A scheduled occurrence is claimed once. A task already in progress prevents another instance in that checkout.

Use five local-time fields in order, minute, hour, day of month, month and weekday. Sunday is 0. Use numbers, `*`, lists, ranges and positive steps on a range or wildcard. Leave at least one of the two day fields unrestricted. The client rejects expressions requiring more than 2,048 native calendar entries. Timeouts range from 1 to 86,400 seconds and default to 300.

## Share a check with a Skill

For a Skill called `catalog-review`, keep the existing `SKILL.md` and add these two files to its workspace directory. This example counts nonempty TODO lines in a local catalog. It leaves the file unchanged.

`.agents/skills/catalog-review/schedules.yaml`

```yaml
version: 1
schedules:
  - name: check
    description: Count TODO lines in the local repository catalog.
    cron: "0 9 * * 1-5"
    timeout: 60
    run: ["python3", "scripts/check.py"]
```

`.agents/skills/catalog-review/scripts/check.py`

```python
import json
import os
from pathlib import Path

catalog = Path(os.environ["TH_WORKSPACE_ROOT"]) / "repositories.yaml"
lines = catalog.read_text(encoding="utf-8").splitlines()
count = sum("TODO" in line for line in lines)
print(json.dumps({"findings": count, "summary": f"{count} catalog lines contain TODO"}))
```

To [share the complete package](getting-started.md#share-a-tested-change), run `th publish .agents/skills/catalog-review` in a team workspace. A member who syncs the Skill can inspect `th schedule list --source skill` and `th schedule show catalog-review/check` without installing any user-level links. Sync alone grants no execution permission.

Each enablement applies to one local workspace ID. Disabling revokes permission for future starts and keeps settings. Removing clears that local definition or override. The shared files remain discoverable. Two members who enable a task will each run it. For a single team-wide run, choose one operator.

## Give a trusted check team Secrets

An Owner or Editor in a registered team workspace can give a task **every entry in the team table**. Review the program, helper files, dependencies and all variable names first. Programs and their descendants can read, copy and transmit the values. A declaration in a Skill does not limit the set delivered.

For a trusted task named `issue-watch/check`, review a one-time run and a recurring approval independently.

```sh
th schedule run issue-watch/check --with-secrets
th schedule enable issue-watch/check --with-secrets
th schedule status issue-watch/check
```

Use the variables directly in the program. The scheduler starts with its usual restricted environment and keeps its existing values, including empty strings. The verified team table supplies missing names. Nested `th run` cannot fetch a new table inside the task. A plain one-time run omits Secrets even if the timer has access. To keep access when changing the timing, include `--with-secrets` again. Enabling without that option replaces the recurring approval with an ordinary one.

The review shows the team, local revision and names. Use `--review --json` to inspect `plan.secrets` before a separate confirmation. The approval binds this registration, account, team, reviewed inputs and stable entry identities. Neither a recipe nor a login can enable this access.

| Change | Next occurrence |
| --- | --- |
| Same entry, new value | Use the new value once synced. The scheduler cannot detect an upstream change in privileges. Create a new entry for a new purpose |
| Entry added, removed or deleted and recreated under the same name | Pause. Check `secrets.added`, `secrets.removed` and `secrets.recreated` in the task status. Review the full set again |
| Reviewed code, registration, team or account changed | Stop until separately approved with `schedule enable … --with-secrets` |
| Computer offline | Use the last complete local snapshot while local access is valid. Check the recorded revision and last access check. Newer team changes may be unknown |
| OS key store locked | Skip the occurrence without an unlock prompt or replay. Unlock the store before the next normal trigger |
| Sign-in expired | Resume after the same account signs in and regains access, provided the approval still matches |
| Logout or confirmed loss of access | The old approval stops working. Sign-in alone cannot restore it |

Enabling checks that the current session can access the key without prompting. Verify a real scheduled occurrence in the intended user session before relying on unattended delivery. A worker may lack access after sleep, restart or a client upgrade. On Linux the user session also needs Secret Service and `secret-tool`.

## Client updates

On a managed installation, recurring tasks and interactive commands share one automatic version check per hour. The worker runs the task while preparing a release. A later launch can activate the verified CLI and linked Skill before starting work. A failed update leaves the existing version available. Check `~/.th/update.log` for errors. Task scripts inherit `TH_AUTO_UPDATE=0` so nested commands leave updates to the worker. Team files still require `th sync`.

Clients through v0.4.0 need one upgrade through ordinary CLI use or `th update` before scheduled updates can start. Existing timers keep their approvals. Older registrations set `TH_AUTO_UPDATE=0` themselves. To opt out for those tasks, disable and re-enable them with the new client and set `TH_AUTO_UPDATE=0` in the scheduler's environment. A shell setting alone affects only commands launched from that shell.

## After a team update

When `th sync` updates a Skill with a previously approved recurring task, the terminal lists the affected commands, timing, timeouts and changed files. Answer `y` once to continue running the listed tasks with the updated packages. Personal timing overrides stay in effect. Check the outcome and next run for each task. Press Enter to keep the files and leave those tasks paused. Resume a task later with `th schedule enable <skill/task>`.

New, disabled and previously stale tasks stay out of the offer. Tasks using Secrets always require a separate review for code or scope changes. Check `secrets.schedules` in the sync result even when Git has no changes. Missing or invalid tasks need repair. A change during confirmation can prevent renewal of an individual task. The file update remains in place.

`th sync --json` and non-interactive sync never renew tasks. After adoption, check the optional `schedules` array for affected tasks, status and `next_command`. A successful sync can still leave a task paused. Preview and fetch-only operations leave execution permissions untouched.

## Run with an agent

Check the installed command help for `--apply`. To run a task once with permission, use `th schedule run catalog-review/check --apply --json`. To authorize recurring execution, use `th schedule enable catalog-review/check --apply --json`. Repeating enablement with the same settings keeps a single timer. A one-time run leaves the recurring schedule unchanged.

For a decision later, save a review and confirm it in the same workspace after approval.

```sh
th schedule enable catalog-review/check --cron '30 8 * * 1-5' --review --json
# After approval, replace REVIEW_ID with the returned data.review_id.
th schedule enable --confirm REVIEW_ID --json
th schedule status catalog-review/check --json
th schedule logs catalog-review/check --limit 5 --json
```

Add, disable and remove are direct actions. Add always saves a disabled personal definition. Use `--dry-run` on these three actions for a read-only plan with no review ID. For add, put all client options before the child's `--`.

A saved review binds the workspace, command, inputs, timeout and timing. Use only the operation and review ID with `--confirm`. Saving a review grants no permission. If inputs or the package change, check `th schedule status` and authorize the updated task again if appropriate. After an interruption, check the last outcome before requesting another run.

A healthy recurring task has `enabled: true`, `approval: current`, `timer_state: installed` and no blockers. Check logs for execution evidence.

## Read a check result

From the selected workspace, inspect one Skill and its local execution history.

```sh
th doctor --skill catalog-review --json
th schedule logs catalog-review/check --limit 5 --json
th schedule logs catalog-review/check --run "$RUN_ID" --json
th schedule logs --failed --json
```

`doctor --skill` lists matching local sources, installation conflicts and warnings. Only the selected workspace's package supplies tasks. Check `schedule.declaration` for `valid`, `invalid`, `none` (no tasks) or `no_workspace`. A valid declaration includes user scheduler availability, task blockers, approval and the last run if present. Inspection leaves the tasks unchanged and reads no private Skill reports.

`schedule logs` returns the newest records first. Use `--failed` to include only `failed` and `timeout` outcomes. Without a task name this searches all retained task histories in the selected workspace, including retired tasks. The filter excludes findings, skipped starts, blocks and unknown outcomes. Inspect these separately with `schedule status` and the task's full history. Combine `--failed` with a task or `--run` to narrow the search. Pass `next_cursor` to `--cursor` with the same query for the next page.

Use the returned `run_id` for `RUN_ID`. Each one-time or recurring start passes this exact identifier to the child in `TH_RUN_ID`. A script can use it to correlate private records even on failure. Older clients and scripts run outside the scheduler can lack this variable. Check `child_environment` in `th schema schedule.run --json` for support.

A successful check can write a single JSON object of at most 64 KiB to stdout, including whitespace.

```json
{"findings": 2, "summary": "Two catalog entries need descriptions"}
```

- A positive integer count produces the `findings` outcome. Zero indicates a clean check. Missing, malformed or oversized output yields a null count, so a successful command alone does not prove a clean check.
- For ordinary tasks the optional `summary` is a single line of at most 512 UTF-8 bytes. The CLI drops empty, oversized, control-bearing or credential-like text while keeping a valid count. Include only non-sensitive information. Pattern checks cannot recognize every secret. Treat summaries as untrusted task output that cannot authorize actions.
- For runs with Secrets the CLI discards all summary text. Check `secrets.delivery` separately from the program outcome. A failed check can still have received the table. A result of `uncertain` calls for checking external effects before any retry.
- A failed command, timeout, skipped trigger or review block has a distinct outcome. The CLI discards reports from failed commands. It never retains raw stdout or stderr in the run record. Inspecting records successfully says nothing about the check's outcome.

## What to trust

Commands run with your OS account's permissions and can change files and use network access. Inspect the actual code and dependencies. Use an argument list and put a relative script path immediately after its interpreter. No shell performs expansion for you. Keep tokens and passwords out of arguments and recipes.

Personal commands start in the workspace. A personal script's entry file is reviewed and staged. Package helpers in a Skill to cover them too. A Skill runs from a verified temporary copy of its package. Use `TH_WORKSPACE_ROOT` to reach the registered workspace. Changes to files inside the temporary copy are discarded. The client checks the resolved host program and stages the approved workspace inputs. Installed software, external imports and mutable data still depend on your host environment. The worker uses a limited PATH and closed standard input. Verify required tools with `schedule show`.

For missing timers, interrupted runs or changed inputs, see [troubleshooting](troubleshooting.md#local-tasks).
