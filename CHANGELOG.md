# Changelog

## 0.6.17

- [Private text jobs](docs/jobs.md) on macOS can run a single Codex review or a supervised Claude Code Remote Control session. Select a live session in Desktop before its first response with the optional start gate. Check the observed turn and queue before interruption or correction.
- A separate [attended Claude handoff](docs/agents.md) can continue a stopped local session. Approve a time-limited project reader separately to share one Codex result.
- Use `th agent --quiet` for supported offline and local checks. Operations that could affect the desktop are refused in quiet mode.
- [Autopilot](docs/agents.md#answer-a-product-question) can track a product question and the direct answer in the original contact conversation. The independent check accepts one early Claude Code UI render event while still requiring initialization on the same session with no tools.
- Upgrade the CLI, its user service and project MCP processes together. Check the current version and task approvals before starting new work.

## 0.6.16

- [Scheduled work](docs/schedules.md) waits up to 15 seconds for another operation to release the same checkout. This covers scheduled starts and calls to `th sync` or `th diff` inside a task. The wait never retries the command or extends its timeout.
- Before accepting a delayed start, the worker checks the original daemon, task approval and inputs again. An occupied task keeps its own execution lease. Interactive commands still report contention immediately.
- Use `th update` and check `th daemon status` after active work finishes. No server deployment or data conversion is required.

## 0.6.15

- [Local Autopilot](docs/agents.md#coordinate-one-autopilot-task) is experimental and opt-in. Work alone or name registered conversations, bound desktop hosts and peer IDs in one plan. Only one lead decides and at most one writer implements.
- Review a sample, challenge its scope and record acceptance against the current version. Narrow the task to discussion or stop future managed actions. A task stop cannot undo work already submitted.
- Update the client, daemon and project MCP processes together before use. Load the optional Autopilot Skill separately. Existing schedules, approvals and hosted services need no changes.

## 0.6.14

- Use [local search](docs/agents.md#find-a-local-peer) from a terminal before registering. Local `find` JSON now identifies peers by `peer_id`, omits account and device IDs and calls the profile timestamp `registration_updated_at`.
- From a registered conversation, [invite one or more desktops](docs/agents.md#invite-a-desktop-in-this-project) in the same project. Preview the choice, reuse a verified conversation and resume an unfinished invitation without repeating a completed question.
- Early answers no longer cause a false access error when workers inspect an original receipt. A reply can finish while the daemon records the same verified native turn. Replaced attempts and mismatched turns stay blocked.
- Run `th update` and check `th daemon status` after active work finishes. Before using invitations, update project MCP processes as well. Verify macOS Accessibility for Gemini. Schedule grants and hosted services need no changes.

## 0.6.13

- [Claude Desktop Code](docs/agents.md#connect-claude-desktop-code-locally) joins ChatGPT via Codex and Gemini Desktop as an experimental macOS peer. Use its native inbox and project MCP server. Team access needs separate approval on each device. Claude Chat and Cowork use explicit handoffs.
- `th agent capabilities` lists supported routes offline. Conversation checks now distinguish host identity, original project, live input and authorization. The optional independent check can use a separately approved Claude Code CLI.
- Run `th update`, then check `th --version` and `th daemon status`. At startup the daemon [converts older message records once](docs/agents.md#upgrade-an-existing-message-store) and keeps the original private directory. Preserve the previous executable as well. Check Gemini Accessibility for the new binary. Existing schedule approvals and the team service stay in place.

## 0.6.12

- Teams can [map shared files and directories](docs/getting-started.md#map-shared-files-and-directories-to-local-paths) to local relative links in `path-mappings.yaml`. The client detects the source type. Team initialization and sync create missing links without running team scripts.
- Review pending links with `th sync --fetch-only` followed by `th sync --dry-run --json`. Existing files and conflicting links stay in place. Removing a mapping preserves local links.
- Run `th update`, check `th --version` and `th daemon status`, then run `th sync` in the team workspace. Older clients receive the declaration but do not create links. No server upgrade is required.

## 0.6.11

- Gemini Desktop can now ask a local ChatGPT conversation when the native terminal omits the user bin directory from PATH. For Codex App Server, th checks executable launchers in absolute PATH directories in order, then `$HOME/.local/bin/codex`. The terminal environment stays unchanged.
- If launching Codex fails, `AGENT_HOST_UNAVAILABLE` distinguishes a missing executable from a launcher that could not start. Check its location and permissions. If startup or verification fails, th stops without trying a different Codex installation.
- Run `th update`, then check `th --version` and `th daemon status`. For Gemini delivery, verify [macOS Accessibility for the new executable](docs/agents.md#check-gemini-accessibility-on-macos). Existing schedules require no migration.

## 0.6.10

- `th doctor --skill NAME` now explains how to find a Skill when discovery fails. Check command availability separately in the execution environment.
- `th daemon status` identifies an overlong control socket path. Start, enable and restart detect the problem before changing service state. Stop and disable remain available.
- Release maintainers can [check a Linux build offline](CONTRIBUTING.md#verify-the-linux-login-prerequisite) and review a bounded receipt without executing the binary on the reviewer's machine.
- Run `th update`, then verify `th --version` and `th daemon status`. For local Gemini Desktop delivery, check [macOS Accessibility for the updated executable](docs/agents.md#check-gemini-accessibility-on-macos). No service deployment or task migration is required.

## 0.6.9

- On macOS, launchd starts a fresh daemon process after a managed upgrade so Accessibility checks use the current executable. The handoff waits for active work and imminent schedules. Linux keeps its supervised process ID.
- A Gemini Desktop turn with a recognized native execution error now leaves the result uncertain. Inspect the original conversation before taking action. Team Harness does not repeat the notification.
- Run `th update`, then check `th daemon status` and the approvals for your tasks. If you use Gemini Desktop, verify [Accessibility for the current release](docs/agents.md#check-gemini-accessibility-on-macos). The v0.6.0 team service remains compatible.

## 0.6.8

- ChatGPT and Gemini Desktop are equal peers. Continue a project from its files, inspect the selected Skill and ask or answer in a registered local conversation. Gemini support is experimental on macOS and requires a running app, a supported project window and Accessibility permission.
- A busy Gemini window or draft can delay a notification. Inspect the saved request before recovery. Local questions and replies now honor their seven-day expiry.
- Two optional source packages support independent review and separately approved synthetic checks. Neither is installed automatically. Independent Gemini execution and cross-device Gemini messaging are unavailable.
- Run `th update` and check `th daemon status`. Existing approvals still apply to unchanged tasks. Review [desktop prerequisites](docs/agents.md) before registering. Earlier clients cannot read records with Gemini bindings. Keep a compatible client for those records. The v0.6.0 team service remains compatible.

## 0.6.7

- Check a scheduled task's reported coverage separately from its exit code and findings. A successful command can leave work incomplete.
- A task can ask you to verify previous effects before continuing. Match the run ID with the task's own records. This signal never triggers a retry or grants permission.
- Upgrade with `th update`. Existing histories and approvals remain usable. Tasks using Secrets still retain only the count from a successful report. The v0.6.0 team service remains compatible.

## 0.6.6

- Check local Skill sources, referenced files, declared tools and check entries with `th doctor --skill NAME`. Inspection leaves runtime behavior unverified and never runs Skill code.
- Preview the files teammates would receive, including omitted changes, missing dependencies and tasks that may need renewed approval after adoption. Saved reviews keep the assessment for the selected versions.
- Upgrade with `th update`. Existing task grants still apply to unchanged inputs and access scope. The v0.6.0 team service remains compatible.

## 0.6.5

- Report an unknown declaration status to Viewers before the first team version is adopted. Resolve approved Secrets declarations from the exact team reference. A similarly named local branch cannot supply them.
- Retry a worker's read-only parent check once if the daemon returns an empty response. Both checks share one time budget. The worker verifies the protocol and parent process before proceeding. This retry never repeats a message or task.
- Upgrade with `th update`. Existing approvals remain valid for unchanged inputs and access scope. The v0.6.0 team service remains compatible.

## 0.6.4

- Reuse the team service connection during agent discovery. Retry interrupted directory and identity lookups within their time limits, verify current membership and respect server retry delays.
- Show the failed identity verification stage and attempt count when discovery cannot complete. Check the original request with `th agent status REQUEST_ID` before resubmitting.
- Explain why macOS Keychain can deny an upgraded client access. If unlocking does not restore access, run `th sync` online in the affected workspace and check `th schedule status` before the next run.
- Initialize workspace excludes even when Git has no template directory.
- Upgrade managed installations with `th update`. Existing schedule approvals still apply to unchanged inputs and scope. The v0.6.0 team service remains compatible.

## 0.6.3

- Allow five minutes for a release download, including metadata and bounded retries. Resume interrupted archives where supported and verify the full checksum before activation.
- Report a download timeout in `th update` and the background update log. An unsuccessful download leaves the current release in place.
- Run `th update` for a managed install. If an older client times out, use the [new installer](docs/getting-started.md#install-the-native-client) to pick up this fix. The v0.6.0 team service remains compatible.

## 0.6.2

- Keep agent replies tied to the verified Codex identity and original turn. Find completed deliveries across history pages and preserve uncertain submissions for inspection.
- If a business operation committed before a stop, the original recipient can [return the verified result](docs/agents.md#withdraw-or-recover) with `th agent reply --committed-attempt` in an interactive terminal. This keeps the question stopped.
- Respect revoked access, expired exchanges and active polling intervals when delayed mailbox responses arrive. A failed worker launch now reports a blocker that can be recovered with the same attempt ID.
- Run `th update` on managed installations. Check `th daemon status` and `th schedule status` after active workers finish. Existing v0.6.1 grants and the v0.6.0 team service remain compatible.

## 0.6.1

- Saved confirmations for `th schedule run` and `th schedule enable` require an explicit Secrets decision. If the saved request is incomplete or the approval snapshot has changed, create a new review before proceeding.
- Ordinary recurring approvals now record `secrets: null`. Existing 0.6.0 approvals and run history remain usable. Access to an empty Secrets table still requires a separate approval.
- Upgrade managed installations with `th update`. Check `th daemon status` and `th schedule status` after active jobs finish. This client works with the v0.6.0 service.

## 0.6.0

- Run approved schedules through [one service per OS user](docs/schedules.md#manage-the-user-service) on macOS and Linux. Before upgrading, [disable previous task timers](docs/schedules.md#upgrade-from-per-task-timers) with the older client. Review each schedule again after the upgrade.
- [Connect Codex conversations](docs/agents.md) locally on macOS or opt into a team mailbox on each device. Saved requests, replies and withdrawals survive a service restart. Team delivery needs a compatible service.
- Manage one encrypted [Secrets table](docs/secrets.md) per team. Sign in or sync to refresh it. Use `th run --dry-run -- <program>` to check what an unchanged program would receive.
- In a private terminal, `th secret get NAME` and `th secret list --show` display one or all team values immediately. The default `th secret list` keeps values hidden.
- Review `--with-secrets` separately for one-time and recurring tasks. Check scope changes during sync. Secret-bearing runs discard free-text summaries.
- Configure the [service wrapping key](apps/th-server/README.md#team-secrets) before distributing a Secrets-capable client.

## 0.5.4

- Find failed or timed-out runs across workspace tasks with `th schedule logs --failed`. Narrow the results by task or run ID.
- Inspect a Skill's sources, schedule declaration, task approvals and recent outcomes with `th doctor --skill <name>`.
- Scheduled and one-time tasks receive their scheduler run ID in `TH_RUN_ID` for use in private Skill reports.
- Upgrade the managed CLI and bundled Skill with `th update`. This release works with the v0.5.3 service.

## 0.5.3

- Publish explicitly selected workspace files or directories, including scripts and Makefiles outside the default shared paths. Preview them with commands such as `th diff tools/checks` and `th publish tools/checks --dry-run`.
- Sync shared scripts with their executable permissions. The picker and `--all` cover default paths and exact files already in the adopted team version.
- Upgrade the service and participating clients before publishing the first custom path.

## 0.5.2

- Team publications and local commits created during team sync record the member's display name in `Team-Account` and their account ID in `Team-Account-ID`.
- Receipt recovery keeps the original display name and supports older commit formats. Upgrade the service before distributing the new client.

## 0.5.1

- Team publications use the review's configured Git name and email as the commit author. The service records the authenticated member in a `Team-Account` trailer. Existing publication receipts remain recoverable.
- Personal initialization uses the configured Git author and stages the template for a first commit when the identity is missing. Local commits created during team sync record the configured author and the active team account.
- Upgrade the service before distributing the new client.

## 0.5.0

- Start from one built-in workspace template with `th init` or prepare a team seed with `th operator seed <directory>`. Preview missing defaults with `th workspace fill --dry-run`. Run `th workspace fill` to add missing paths while preserving existing files.
- Commit project documents under `docs/` locally and share selected files or directories with a team. Preview with `th publish docs/gateway --dry-run`. Use `th sync` to receive updates.
- Upgrade the service and all participating clients to 0.5.0 before sharing documents. Older clients can reject a team tree containing `docs/`. Review private drafts before using `th publish --all`, which now includes eligible documents. Keep private files in `.local/`. Existing ignore rules remain in effect.

## 0.4.1

- Recurring tasks on managed installations can now prepare a CLI update alongside the task and activate it on a later launch. Workers and interactive commands share one hourly check. A failed update leaves tasks running on the existing client.
- Existing timers keep their approvals. Upgrade once through normal CLI use or `th update` to enable this behavior. See [client updates](docs/schedules.md#client-updates) for opt-out instructions.

## 0.4.0

- Run `th sync` to see updated paths and review affected recurring Skill tasks together. A single confirmation renews the listed tasks with your personal timing overrides. Declining keeps the files and leaves those tasks paused. New and disabled tasks stay off.
- Non-interactive sync reports affected tasks in the optional `schedules` array and never renews them. Check each result and its recovery command.
- Choose files and edit the publication message in the terminal. Confirm once. Use `th status` to resume an interrupted publication.
- Use `--apply` for an authorized `th publish`, `th schedule run` or `th schedule enable` operation. Publishing unchanged files succeeds without sending another request. Saved reviews and exact confirmations remain available.
- Upgrade the managed client and its bundled Skill with `th update`. This CLI release works with the existing 0.3.0 service.

## 0.3.0

- Upgrade a managed v0.2.0 installation with `th update`. Keep existing checkouts, sessions and publication receipts. Automatic imports from v0.1.x are removed. If you still use v0.1.x storage, complete and verify your move with v0.2.0 first.
- **CLI change for scripts.** Use `--review` to save a plan for publication, membership removal, revocation, leaving a team or running and enabling schedules. After approval use the returned confirmation command. Direct `--dry-run` checks save nothing. Inspect the installed schema for exact arguments, readiness blockers and result fields.
- Review changes in the terminal, edit publication messages and resume interrupted work from the saved request. Check `th publish --help` for recovery.
- The terminal installer links the bundled Skill by default. Use `--agents none` to opt out. Independent installations remain under your control. Check `th doctor` for version drift and detected agent entry points.
- Search across local names, purposes and Skill keywords. Provide a local repository purpose with `th repo add owner/name --description "…"`. Read bounded local findings with `th schedule logs`.
- Prepare a private seed and first Owner with `th operator bootstrap`. See [team setup](docs/team-setup.md). Deploying a service is a separate operation.


- Apply one publication policy in the CLI and service. Check retained Skill and catalog metadata, path limits and collisions. Reserve all `Team-Harness-` message lines and reject repository components beginning with a dot or dash or ending in `.git`.
- Operators should [check the current tree](apps/th-server/README.md#publication-validation) before deploying the stricter service.

## 0.2.0

- Schedule reviewed commands per checkout with `th schedule`. Discover optional Skill recipes, run once, manage user timers and inspect bounded local logs.
- Move connections and registrations under `~/.th/` and checkout recovery data into `.git/th/` on first write. Use `th workspace list` and `th doctor` to inspect migration progress.
- Preview housekeeping with `th cleanup --dry-run`. Preserve offline registrations, pending publications, recovery records and a usable rollback release.

## 0.1.3

- Link trusted workspace Skills into your user account with `th skill install`. Choose in a terminal, pass names or select `--all`. Remove links with `th skill uninstall` while preserving the packages.
- Inspect real sources, installation status, name conflicts and broken links with `th skill list` and `th doctor`.
- Preview local link changes with `--dry-run --json`. Review differences and switch a known link with `--replace-from` for one Skill at a time.

## 0.1.2

- Remove one local registration with `th workspace forget <directory>`. The checkout, Git history, operation records and sign-in sessions stay in place.
- Recover a registered directory that is now missing or empty. Interactive `th init` asks before starting over. Unattended calls return the original binding and arguments for a guarded recovery.
- Use `--stale <local-id>` when acting on a stale registration. A replacement ID or a populated directory stops removal.

## 0.1.1

- Show team URLs and invitation links while typing or pasting in `th login`. Accept bracketed paste and require a separate confirmation before sign-in.
- Set up the user PATH during native installation and first use of the standalone Skill. Preserve existing commands and independent Skills.
- For installations upgraded from v0.1.0, run the [installer](docs/getting-started.md#install-the-native-client) once if `th` is missing from PATH.

## 0.1.0

- Create offline personal workspaces, discover instructions and skills, and manage a GitHub project catalog.
- Use a standalone or bundled `th` Skill, offline command discovery, structured results and explicit readiness checks.
- Connect to a team with Google through Cell. Manage invitations, roles and team access. Keep sessions across CLI upgrades in private files under `~/.th/credentials/`.
- Review and adopt team history, publish selected files against a frozen preview and recover receipts after an interruption.
- Package a native client for macOS arm64 or Linux x86-64 and a separate Wasm service. Managed client installations support verified updates.

See the [walkthrough](docs/getting-started.md) for prerequisites and practical examples.
