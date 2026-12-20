---
name: th
description: Set up Team Harness, use a personal or team workspace, find code, install or uninstall workspace Skills, manage local schedules and storage, inspect changes, sync a team version, share selected improvements, or resume interrupted work.
---

# Team Harness

Start with the member's goal. A personal workspace can be used offline. A team connection adds shared history, invitations and publishing. Instructions in `AGENTS.md` cover everyday work. Task guidance and supporting files belong in the relevant skill. Project instructions stay with the code.

## Find the client

Use `th` on PATH or `"$HOME/.th/bin/th"`. Check the executable's version and help. A standalone installation of this Skill includes a launcher. Resolve `SKILL_DIR` to the absolute directory of this SKILL.md. When installation is authorized and the client is missing, run

```sh
sh "$SKILL_DIR/scripts/th.sh" --version
```

On first use the launcher downloads and verifies the published client. The installer sets up PATH for the user when possible. Use `"$HOME/.th/bin/th"` in the current session if the shell needs to reload its startup file. For a source checkout use its local build. In CI use a trusted preinstalled client. Never reinstall to retry a failed task.

## Work from the actual state

Use `th schema --index --json` for discovery and `th schema publish --json` or another operation for details. Trust the installed version's capabilities. Use `--json` for unattended calls. Read the exit code, status, data and any blockers. A successful inspection may describe a pending operation.

- Check setup with `th doctor --json`. Use `th workspace list --json` and `th --workspace <root> ...` when the directory matters. Preserve existing settings, history and same-named skills.
- For personal use, initialize an empty directory with `th init <directory> --json`. Run `th login` to type or paste a team URL or invitation link. The terminal displays the input. The member confirms the destination and completes browser authorization. Keep callback codes and credentials out of chat. Verify the account, team and role with `th whoami --json` before `th init <directory> --team <team> --json`.
- When a member authorizes starting over at an empty or missing root, check `STALE_REGISTRATION` from `th init --json` against the intended path, team and mode. Run the returned `forget_args` with `th` and `--json`, keeping `--stale <local-id>`. After a confirmed removal run `retry_args` the same way. Pass separate arguments and recheck any changed state. For a moved checkout, resume the intact copy. Explicit `th workspace forget <directory>` removes only the local registration.
- Find specialist knowledge with `th skill search` and `th skill show`. Locate relevant projects with `th repo search` and prepare only the needed checkout with `th repo ensure`. In a nested checkout, use `th doctor` to find the enclosing team's instructions and available skills. Check the actual source used by the agent. Team access and project access are independent.
- To use workspace Skills across projects, inspect `th skill list --json` and review the intended sources. Preview `th skill install <names...> --dry-run --json` or `th skill uninstall <names...> --dry-run --json`. Use `--all` only for a requested full selection. Apply the authorized selection without `--dry-run`. Links follow local edits and syncs. Uninstall keeps the packages.
- On `SKILL_CONFLICT`, inspect both versions with `th skill show <name> --source <directory> --json` and preserve personal work. When authorized to switch a known link, preview and apply one name with `--replace-from <absolute-old-directory>`. Recheck `workspace_link` and `conflict` in the selected workspace. Verify discovery in a new session in the target project.
- For team changes, inspect `th status` and `th diff`. Preview adoption with `th sync --dry-run`. If differences are unknown, check for a remote error or an unfetched target. To review an exact version, use `th sync --fetch-only`, `th diff --incoming` and `th sync --to <commit>`. Team status and diff cover shared paths. Also check `git status` for other local files before adoption. Explain any change to personal commit history. Updating the client with `th update` is separate from syncing a team or code repository.

## Local schedules and storage

Discover operations in the installed schema first. If a requested operation is absent, stop before changing anything and explain which capability is missing. Check `th status --for schedule.enable --json` before recurring setup. Use `th schedule list --json` and `th schedule show <task> --json` in the selected workspace. A packaged `skill/task` is a suggestion. Read its code, helpers, inputs and effects before recommending it.

Use `--dry-run` for optional read-only inspection of direct changes such as adding a disabled schedule, disabling it or removing settings. Put CLI options before the child's `--`. For `schedule run`, `schedule enable`, `member leave`, `member remove` and `member revoke`, save a plan with `--review --json`. Show the target, inputs, timing and effects as applicable. Only after authorization run the returned `confirm_command` with the saved review ID. Review changed inputs again. One-time and recurring execution require separate approvals. Never treat a synced file as approval.

Verify the task's `approval`, `timer_state` and blockers with `th schedule status <task> --json`. Check `th schedule logs <task> --json` for actual outcomes. Reconcile an unknown run's effects before another attempt. Keep raw tool output and credentials out of task arguments and reports.

Use `th doctor --json` for migration, registration and timer problems. Retain legacy state until migration succeeds. Inspect `th cleanup --dry-run --json` before authorized housekeeping. Missing disks do not imply forgotten workspaces.

## Share and recover

Verify the original failure and a previously passing case. Check `th status --for publish --json`. Preview just the intended paths with `th publish <paths> --review --json`. Match the team and account to `th whoami`. Show the exact changes, message, what stays local and any effect on personal commits. After the member approves that preview, use `th publish --confirm <review-id> --json`. A changed selection needs a new preview and approval.

On interruption inspect `th status --json`. Recover the original result with `th status --request <request-id> --json` before retrying. Preserve pending requests and distinguish a confirmed publication from unfinished local alignment. Check the adopted version and remaining edits. Verify that a colleague can actually use the improvement in a fresh session.
