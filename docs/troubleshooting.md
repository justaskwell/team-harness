# Troubleshooting

Check the executable, directory and account first. Run `th --version`, `th doctor --json` and `th workspace list --json`. On a shared account, select the intended connection with `th whoami --team <alias>`. Use `th --workspace <root> status --json` to inspect a specific checkout.

## Access and sign-in

| Symptom | Next step |
| --- | --- |
| The agent loads the service health Skill | Use the [client Skill](../skills/th/SKILL.md) and check its source with `th skill show th`. |
| A command reports a personal step | Run `th login` in an interactive terminal. Type or paste the team URL or invitation link, press Enter and review the destination. Keep browser callbacks and session credentials private. |
| The login prompt says “hidden” | This is the v0.1.0 prompt. Run `~/.th/bin/th update` on a managed installation and check the version. From v0.1.1 the prompt shows your input and accepts bracketed paste. |
| Login is required after switching builds | Run `th login <service-url>` with the same account. The CLI leaves entries in older system stores untouched. |
| The credential store is unavailable | Check that you own `~/.th` and only you can write to it. Verify ownership and modes of `~/.th/credentials/` (`0700`) and its session files (`0600`). Use real directories and regular files without links. Check metadata only. |
| The identity service is unavailable | Keep local changes. Retry a read once connectivity returns. Cached roles alone cannot establish permission. |
| A protected request returns 401 or 403 | Verify the account, selected service, current membership and required role. If membership ended, local history remains available. Ask the Owner about rejoining. |
| GitHub asks for authentication or denies access | Check the selected GitHub account privately with `gh auth status`. `PROJECT_AUTH_REQUIRED` indicates a sign-in problem. For `PROJECT_ACCESS_REQUIRED`, verify the account's project permissions. Team membership grants no project credentials. |
| A repository is missing or hidden | `PROJECT_NOT_VISIBLE` leaves both possibilities open. Check the name and account before changing the catalog or an existing checkout. |
| The project lookup failed | Check `th doctor --repo owner/name --json`. For `PROJECT_CLIENT_FAILED` check the local `gh` installation. For `PROJECT_LOOKUP_FAILED` or `PROJECT_RESPONSE_INVALID` check connectivity and the CLI response. Retry a service error later. For `PROJECT_RATE_LIMITED` respect `retry_after` in seconds when supplied. |

## Workspace Skill links

Run `th doctor --json` and `th skill list --json` in the workspace. Follow `next_cursor` for later pages. Each real source has one row, even if it has several entries. `installed` means the source has a user entry. `workspace_source` marks a valid source for installation from this workspace. A project-only Skill can still be visible locally. `workspace_link` identifies the direct user link to the selected workspace. `conflict` can be true on an installed Skill when another source uses its name. Use `th skill show <name> --source <absolute-directory>` to inspect each candidate. Agent discovery can vary by project. Verify the actual path in a fresh session.

If `th doctor --skill NAME` reports `SKILL_NOT_FOUND`, check the Skill name and search locations with `th skill list`. For example, `th doctor --skill git` looks for a Skill named `git`. Run `command -v git` in the target environment to check command resolution. For a known Skill, inspect `skills[].readiness.tools` for declared programs. Verify the required version and behavior separately.

A `SKILL_CONFLICT` stops the batch before any link changes. Check each item's `current_source`, `source`, `target` and file comparison. A null `identical` means the comparison was inconclusive. Check both packages manually and preserve any local work. To switch a known link after review, supply its exact old directory as an absolute path.

```sh
th skill install check-release-notes --replace-from "$HOME/personal/skills/check-release-notes" --dry-run --json
th skill install check-release-notes --replace-from "$HOME/personal/skills/check-release-notes" --json
```

This switches one link and leaves both source directories intact. It cannot replace a regular file, directory, missing target or unrelated link. For a broken link, review the destination in `th doctor` and uninstall from the owning workspace if it still exists. Otherwise inspect and repair the entry separately. After an interruption or `SKILL_LINK_FAILED`, recheck the links and preview again. Some items may already have changed.

## Stale workspace registration

A directory can remain in `th workspace list` after it is removed from disk. If you moved the original checkout, use the intact copy to preserve any local work. Starting over in a new directory can fetch team history, but cannot recover personal edits from a deleted checkout.

Run `th init "$DIR" --team "$TEAM"` for the original team, or omit `--team` for a personal workspace. If the registered directory is missing or empty, confirm the displayed target to replace its registration and initialize it again. Press Enter to cancel. Check the original binding when the requested team differs or a nonempty directory has invalid metadata.

With `--json` or `--non-interactive`, a matching stale registration returns exit 4 and `STALE_REGISTRATION` without a prompt. For an authorized fresh start, check the returned path, mode, team and local ID against the intended workspace. Use the returned `data.forget_args` and `data.retry_args` as argument arrays for `th`, appending `--json` to each. For example, the two commands for a team are

```sh
th workspace forget "$DIR" --stale "$LOCAL_ID" --json
th init "$DIR" --team "$TEAM" --json
```

Proceed to initialization only after checking the first result. A successful forget reports `forgotten: true`. If no registration remains, it reports `forgotten: false`. Recheck the target before continuing in that case. If the old ID or directory contents changed, inspect the new state. Keep the guard on recovery attempts. For `BUSY`, wait for the other operation to finish. For `WORKSPACE_CONFLICT`, verify the path and binding before changing anything.

## Permissions in an agent session

A read-only session can inspect existing workspaces. Sync and publication also write to the selected workspace, its Git metadata and its local operation records. If the agent cannot write those paths, keep the original workspace and request. Resume from a terminal or session with access to those specific paths. Use `th status --json` to identify unfinished work. A verified download checkpoint can be reused by `th sync`.

## Publication size and team limits

Check `encoded_bytes` in the preview. Escaped text and binary content can make a request larger than the original files. If `exceeds_size_limit` is true, the client stops before sending. Only `--review` saves a preview for later inspection. Review a smaller selection that still works as a unit. The client limit is 4 MiB. A smaller request can still exceed the service's available capacity.

For `TEAM_RATE_LIMITED`, respect `retry_after` in seconds when supplied. If capacity remains unavailable, ask the operator to check the team's quota. If a publication is pending, check its receipt before retrying.

## An interrupted publication

Run `th status` in the original workspace. If the team already has your change, finish the local update with `th sync`. If the outcome is unknown, keep the original request and follow the displayed guidance. Checking status never resends files.

For a detailed investigation or automation, use the saved IDs.

1. Run `th status --json` in the original workspace. Look for the saved request and preview IDs. Preserve `.git/th/` and the matching registration under `~/.th/workspaces/`.
2. Inspect the exact selection with `th status --preview <id> --json`. Check the official result with `th status --request <id> --json` using the original member account. Lookup sends request metadata and follows the official history.
3. If confirmed, verify the commit and run `th sync` when local alignment remains pending. A teammate may already have published a newer version. If still pending, preserve the original request. Check again before any retry. Only retry a still-authorized, unchanged preview with the original confirmation ID.
4. If another publication took the same base, review incoming changes and synchronize. Check what remains local before publishing again.

## Sync and conflicts

Use `git status`, `th diff` and `th diff --incoming` to locate overlapping edits. Preserve staged changes, untracked files and the reported recovery ref. Resolve the affected paths locally, then rerun `th sync`. After a truncated download, an intact verified checkpoint may be reused. If a single commit exceeds the deployment's limits, the operator needs to review capacity. An HTTP success status alone says nothing about pack completeness.

## Local tasks

- Use `th schedule logs --failed` to find failures and timeouts across this checkout. For a Skill task such as `catalog-review/check`, use `th doctor --skill catalog-review` to verify the source, recipe and task inputs. See [run records and diagnostic fields](schedules.md#read-a-check-result).
- Check `th schedule status <task>` and `th schedule logs <task>`. If coverage is incomplete, identify what remains. If verification is required, reconcile effects using the original run ID before deciding how to continue. If the inputs changed, check the package and command. To authorize them again, use the displayed `th schedule enable` command. A missing shared package can still have a local approval. Use `schedule disable` to revoke it.
- Check `th daemon status` for manager availability, automatic startup, readiness and loaded revisions. When dispatch is pending, check the [user service](schedules.md#manage-the-user-service) before changing any approvals. Preserve unfamiliar service files and inspect the reported conflict. If a [message](agents.md#withdraw-or-recover) is pending, check listener readiness, the route and the original request ID.
- For `DAEMON_SOCKET_PATH_TOO_LONG`, check the full path to `$HOME/.th/daemon/control.sock`. The operating system limits its length in bytes. Repeated starts cannot shorten it. For a new isolated test, choose a shorter private home before setup. For an existing installation, verify the expected home and preserve the service, task grants and receipts. Avoid moving the socket into a shared directory. You can still stop or disable the service.
- If a task is busy, let it finish. For an unknown result, check the original run ID, child processes and external effects. A repeated confirmation cannot establish that the original command had no effects. After reconciling an abandoned run, review `schedule remove` to retire it. Recreate a personal definition if needed.
- Reconnect an offline disk or register the original checkout at its new path with `th init <directory>`. A copied ID, a changed binding or a replacement directory needs investigation. Forgetting a registration revokes its schedule approvals. Use `schedule remove` first if you also want to discard personal settings.

## Storage and cleanup

Inspect `th workspace list --json` and `th doctor --json`. The CLI reads connections from `~/.th/config.json`, registrations from `~/.th/workspaces/index.json` and recovery records from each checkout's `.git/th/`. It does not import older layouts. If a registration is blocked or a directory lacks its binding, preserve the original files and recover the matching records before retrying. A workspace's `.local/` belongs to the user.

Run `th cleanup --dry-run --json` to inspect candidates, reasons and protected items. Use `th cleanup --json` to recheck and remove eligible items. Add `--workspace <root>` to restrict the scope to one registered checkout and its logs. The global command also checks abandoned installer downloads and superseded managed versions. Current, pending, in-use and rollback versions are protected. Unverified copies are left for inspection.

Membership reviews live in `~/.th/reviews/<connection_id>/` and work outside a checkout. For example, use `th member remove <member> --team <team> --review --json`, verify the account, role and subject, then use `th member remove --team <team> --confirm <review-id> --json`. The same process applies to leaving and revoking invitations. Check membership or invitation history after interruption. Global cleanup protects pending effects and skips locked connections. Workspace cleanup covers local schedules and frozen publications.

Unsubmitted reviews and local diagnostics become eligible after 30 days. Task history is also capped at 256 records per task. Publication requests and matching snapshots, recovery journals, sessions, registrations and user files are preserved. Keep all pending work intact even after a long absence.

## Installation and recovery

- If `th` is missing, run `~/.th/bin/th --version` and `command -v th`. The [installer](getting-started.md#install-the-native-client) prefers a link at `~/.local/bin/th` when that directory is on PATH. It preserves an existing command or occupied link. Check which executable the shell resolves before using it.
- The fallback updates `~/.zshrc` for zsh, `~/.bashrc` and the first applicable login file for Bash, or `~/.profile` for a POSIX login shell. Open a new terminal or run `export PATH="$HOME/.th/bin:$PATH"` for the current shell. CI and background updates skip this setup. For unsupported shells or custom startup files, add `~/.th/bin` to your user PATH manually.

- For an unmanaged build, update through the original installation method. For a managed install, inspect `~/.th/current`, `~/.th/bin/th` and `~/.th/update.log`. Check that no installer is active before clearing a stale `.install-lock` directory.
- The installer shares five minutes across version lookup, checksums, archive transfer and retries. It can resume an interrupted archive in the same run. A timeout leaves the active release intact. Check connectivity and retry `th update`. If an older client still stops at 45 seconds, use the [current official installer](getting-started.md#install-the-native-client) to install 0.6.3 or later. Keep HTTPS and checksum verification enabled.
- To pin or roll back an available release, set `TH_AUTO_UPDATE=0` and use the trusted install script with `--version X.Y.Z`. Verify the binary and linked Skill before resuming work. Keep the last working version if a download or checksum fails.
- To uninstall, withdraw any team registrations you want to remove and check their receipts. Run `th daemon disable`, then log out of each connection you want to revoke. Disabling the service keeps local approvals and message history. Remove `~/.local/bin/th` only if it points to `~/.th/bin/th`. If the installer added a `# Team Harness` PATH entry, remove just that entry. Inspect the links. Remove only installer-owned files and links, including the managed Skill link pointing at `~/.th/current/skills/th`. Keep `~/.th/credentials/` for any connections you still use. Independently installed Skills, local configuration, registrations, Git checkouts and pending requests are separate. Preserve them unless you intend to retire them.

## Building from source

Check the [toolchain](../rust-toolchain.toml) and access to crates.io and the public Cell SDK. Install `wasm32-wasip2` for the selected toolchain. For local service checks use `make cell-check CELL=/absolute/path/to/cell` and the same override for `dev`, `smoke` and `pack`. Keep the local session running while testing it.

For unresolved failures, supply the platform, tool versions, operation and sanitized error. Follow the [reporting guide](../SECURITY.md).
