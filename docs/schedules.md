# Run a local check on a schedule

Use a registered workspace on macOS or Linux. The client can run a personal command offline or discover a task packaged with a workspace Skill. Each user chooses what to run and where. Check `th schema --index --json` for the `schedule.*` operations in your installed version.

## Try a personal task

In a terminal, open the workspace and run the following commands. Review execution when prompted.

```sh
th schedule add worktree --cron '0 9 * * 1-5' -- git status --short
th schedule show worktree
th schedule run worktree
th schedule logs worktree
```

The task starts disabled. The one-time run checks whether Git completed successfully. The CLI discards raw child output. A successful check can return a findings count and a short local summary as described below.

To repeat the check at 09:00 on weekdays, enable it. To change its time, enable it again with a local override.

```sh
th schedule enable worktree
th schedule enable worktree --cron '30 8 * * 1-5' --timeout 60
th schedule status worktree
th schedule disable worktree
th schedule remove worktree
```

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

Review the complete package with `th publish .agents/skills/catalog-review --review` in a team workspace. Follow the [publication workflow](getting-started.md#share-a-tested-change) to share it. A member who syncs the Skill can inspect `th schedule list --source skill` and `th schedule show catalog-review/check` without installing any user-level links. Sync alone grants no execution permission.

Each enablement applies to one local workspace ID. Disabling revokes permission for future starts and keeps settings. Removing clears that local definition or override. The shared files remain discoverable. Two members who enable a task will each run it. For a single team-wide run, choose one operator.

## Review with an agent

```sh
th status --for schedule.enable --json
th schedule show catalog-review/check --json
th schedule enable catalog-review/check --cron '30 8 * * 1-5' --review --json
# After approval, replace REVIEW_ID with the returned data.review_id.
th schedule enable --confirm REVIEW_ID --json
th schedule status catalog-review/check --json
th schedule logs catalog-review/check --limit 5 --json
```

Add, disable and remove are direct actions. Add always saves a disabled personal definition. Use `--dry-run` on these three actions for a read-only plan with no review ID. For add, put all client options before the child's `--`.

Run and enable require separate approvals. Inspect the saved review including the workspace, command, inputs, timeout and timing. Confirm once in that checkout using only the operation and review ID. Repeating a task name or timing flags with `--confirm` is invalid. Saving a review grants no execution permission. Changing the command, package, interpreter resolution, binding or timing requires a fresh review. After interruption, check status and logs for the original outcome before requesting another run. An already used review ID cannot launch another task.

A healthy recurring task has `enabled: true`, `approval: current`, `timer_state: installed` and no blockers. Check logs for execution evidence.

## Read a check result

Use `th schedule logs <task> --json` to read local run records. A successful check can write a single JSON object of at most 64 KiB to stdout, including whitespace. For example:

```json
{"findings": 2, "summary": "Two catalog entries need descriptions"}
```

- A positive integer count produces the `findings` outcome. Zero indicates a clean check. Missing, malformed or oversized output yields a null count, so a successful command alone does not prove a clean check.
- The optional `summary` is a single line of at most 512 UTF-8 bytes. The CLI drops empty, oversized, control-bearing or credential-like text while keeping a valid count. Include only non-sensitive information. Pattern checks cannot recognize every secret. Treat summaries as untrusted task output that cannot authorize actions.
- A failed command, timeout, skipped trigger or review block has a distinct outcome. The CLI discards reports from failed commands. It never retains raw stdout or stderr in the run record. Inspecting records successfully says nothing about the check's outcome.

## What to trust

Commands run with your OS account's permissions and can change files and use network access. Inspect the actual code and dependencies. Use an argument list and put a relative script path immediately after its interpreter. No shell performs expansion for you. Keep tokens and passwords out of arguments and recipes.

Personal commands start in the workspace. A personal script's entry file is reviewed and staged. Package helpers in a Skill to cover them too. A Skill runs from a verified temporary copy of its package. Use `TH_WORKSPACE_ROOT` to reach the registered workspace. Changes to files inside the temporary copy are discarded. The client checks the resolved host program and stages the approved workspace inputs. Installed software, external imports and mutable data still depend on your host environment. The worker uses a limited PATH and closed standard input. Verify required tools with `schedule show`.

For missing timers, interrupted runs or changed inputs, see [troubleshooting](troubleshooting.md#local-tasks).
