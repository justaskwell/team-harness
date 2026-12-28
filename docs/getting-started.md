# Using Team Harness

## Choose an entry point

Use Git with a configured author identity for personal commits. Team adoption needs Git with `merge-tree --write-tree --merge-base`. Check `git merge-tree -h` for both options. The prebuilt client supports Apple Silicon macOS and Linux x86-64 with glibc. The installer uses a POSIX shell, curl, tar and either sha256sum or shasum. The project catalog uses the GitHub CLI for repository metadata.

### Install the Skill first

Read the [official Skill](../skills/th/SKILL.md) from a trusted checkout. For hosts that load user Skills from `~/.agents/skills/`, you can copy the complete `skills/th/` directory to an unused `~/.agents/skills/th/` path. Keep both scripts in that copy. The [Codex installer example](../README.md#start-with-the-th-skill) uses Node.js for `npx`. In a fresh session ask the agent to identify its Skill and client. The standalone launcher looks for `th` on PATH and then `~/.th/bin/th`. With your approval, it can download a published client if both are absent. The standalone Skill stays under your control.

### Install the native client

For a managed client and matching Skill, use the recommended terminal installation. Download the installer from the [latest release](https://github.com/justaskwell/team-harness/releases/latest) into an empty directory. Review it before running it. The installer checks the platform archive against the release checksums. Use `--agents none` for a CLI-only setup or `--version 0.2.0` to pin a version.

```sh
curl -fsSL https://github.com/justaskwell/team-harness/releases/latest/download/install.sh -o install.sh
sh install.sh
```

The installer makes `th` available to your user. When `~/.local/bin` is already on PATH, the installer can link `th` there. Otherwise it can add `~/.th/bin` to a supported shell startup file. Follow the installer message and open a new terminal if needed. In the current shell you can always run `~/.th/bin/th`.

```sh
th --version
th doctor --json
```

If the user entry is free, the installer links `~/.agents/skills/th` to the bundled Skill. It preserves an independent Skill. Start a new agent session after changing the active copy.

Doctor reports observed configuration paths, which cannot prove that a running agent loaded the Skill. On `SKILL_VERSION_DRIFT`, refresh the independent copy with its original installer. Automatic updates switch the client and managed Skill. To add a missing PATH entry to an existing installation, run the new installer once. See [installation and recovery](troubleshooting.md#installation-and-recovery) for shell support and conflicts.

Eligible commands and [the user service](schedules.md#client-updates) on a managed install can prepare a newer release in the background, at most once an hour. An eligible invocation or the running daemon can activate the new executable and linked Skill together. Use `th update --json` to check immediately. Set `TH_AUTO_UPDATE=0` to disable automatic checks and activation. In CI preinstall a trusted version. See [repair, rollback and removal](troubleshooting.md) if an update fails. Client upgrades never sync a team or publish changes.

### Build from source

Use [rustup](https://rustup.rs/) with the [pinned toolchain](../rust-toolchain.toml) and Python 3. The first build downloads dependencies. A source build is managed by its builder.

```sh
make build-cli
export PATH="$PWD/target/release:$PATH"
th --help
```

## Start offline

Use a new or empty directory. For a new, unregistered directory, omitting `--team` creates a personal workspace.

```sh
th init "$HOME/my-harness"
cd "$HOME/my-harness"
th status
th skill list
th workspace list
```

Personal initialization commits the starter files with your configured Git name and email. If Git has no configured author, the starter files stay staged for your first commit. In that case, `th status --json` reports `head: null`.

Ask your agent to try the bundled `.agents/skills/check-release-notes/SKILL.md` and adapt it to your project. Run a passing example and a failing example before keeping the change.

```sh
th skill search release
th skill show check-release-notes
th diff
```

Keep workspace project notes in `docs/<project>/`, for example `docs/gateway/README.md`. Create the folder when needed. Link to documentation already maintained in the source repository. Use Git to commit documents locally. A team connection adds [selective publication](#share-a-tested-change) and sync. The [repository catalog template](../examples/workspace/repositories.yaml) starts empty at the workspace root.

Keep everyday guidance in `AGENTS.md`. For a code project, `th repo add owner/name` records a GitHub project in `repositories.yaml`. Pass `--description "Local purpose"` to override the GitHub description. A blank override is rejected. Search offline with quoted terms such as `th skill search "release 检查"`. All terms must match, and exact names sort first. Read the catalog with `th repo list` or `th repo search <keyword>`. Use `th repo ensure owner/name` to obtain a checkout and `th repo sync owner/name` for an explicit update. These operations use your own GitHub CLI and Git access. Removing a catalog entry leaves the checkout on disk.

## Continue in another desktop

ChatGPT Desktop, Gemini Desktop and Claude Desktop are equal peers. Any of them can start a project, leave evidence and complete the next authorized change. Open the checkout in the other desktop with just the current goal and permissions. Check that each participant sees the approved files and Skill packages. If a desktop lacks access, [relay only selected material](peer-review.md#relay-one-read-only-review) with permission. This workflow also works offline without registering a conversation or running the daemon.

Run `th doctor --json` in the task checkout. `project_entries` shows the paths, types and origins of observed guidance, READMEs, documentation directories and catalogs. An independent worktree uses its own entries and the enclosing workspace's. The list can show `CLAUDE.md`, `.claude/CLAUDE.md`, `GEMINI.md`, `AGENTS.override.md` and the shared `AGENTS.md` together. Check project `.claude/skills/` sources with `th doctor --skill NAME` and use `th skill show NAME --source PATH` to resolve conflicting copies. User Claude profiles remain metadata-only. Project discovery alone does not install, schedule or publish a Skill. `instructions` retains the existing AGENTS selection with overrides. A path or user configuration in `agent_entries` cannot establish which instructions a desktop loaded. Check the actual source and resolve any conflicting guidance before relying on it.

If automatic discovery misses a package, use `th skill search release` and `th doctor --skill check-release-notes --json`. Each matching source provides an absolute `guide` path to its `SKILL.md`. For ambiguous names, compare `th skill show <name> --source <directory>` for each source. Read the selected guide and verify the result on a safe input with the member's permissions. This needs no user-wide installation.

For example, an author can record a decision in `docs/gateway/README.md` with the tested revision and a missing regression case. The next session can check the current changes, add the case and verify the fix. A prior test result gives evidence for that revision. Recheck uncertain effects and obtain any missing authorization before acting.

## Fill missing template files

The CLI embeds [one workspace template](../examples/workspace/). The same local tools, files and conventions apply with or without a team connection. A team operator can [prepare the team seed](team-setup.md#initialize-the-private-repository) offline. Joining a team checks out its published files. Running `th init` again on an existing workspace keeps its contents.

From an initialized workspace, preview the paths first. To select a different checkout, pass `--workspace <root>`.

```sh
th workspace fill --dry-run
th workspace fill
th status
```

The template includes `AGENTS.md`, `README.md`, `.gitignore`, `repositories.yaml` and directories for notes, checkouts and Skills. It also includes the example `check-release-notes` Skill. Existing files keep their contents, including empty files. A symbolic link or conflicting path type stops the check.

**Check intentional deletions before applying.** Fill uses the bundled defaults for every missing path. To recover a customized version, restore it from Git first. Fill leaves the index and history untouched. Review any local changes before publishing. After an interruption, preview again to see what remains.

## Map shared files and directories to local paths

To expose the same instructions and Skills at several paths, add `path-mappings.yaml` at the team workspace root. Both paths are relative to that root. For example, for a team that already shares `AGENTS.md` and at least one Skill:

```yaml
mappings:
  - source: AGENTS.md
    target: CLAUDE.md
  - source: .agents/skills
    target: .claude/skills
```

The client infers the source type from the selected team version. A file has an exact entry. A directory has shared files beneath it. Team `th init` and `th sync` verify the local type, create missing parents and make relative links. This example creates `CLAUDE.md -> AGENTS.md` and `.claude/skills -> ../.agents/skills`. The client runs no team scripts for this step.

**Review the source and destination together.** A directory link exposes all local contents, including unpublished files. Check which files the consuming tool will load or execute. Editing through a link can change the source. If the team already tracks `CLAUDE.md` or files under `.claude/skills/`, keep them until the team has reviewed a migration.

- Declare up to 32 mappings. Multiple targets can share a source. Keep targets separate from shared files, mapped source directories and other targets.
- Use portable workspace paths. Absolute paths, traversal, Git metadata, `.local/`, `.worktrees/`, `repositories/`, the declaration itself and chained mappings are excluded.
- Review with `th publish path-mappings.yaml --dry-run` at the workspace root. Include new sources in the selection. Share the declaration and sources through Git. Only the client creates links.
- Older clients receive the declaration without creating links. For checkouts also used by older clients, list local targets in `.gitignore`, such as `/.claude/skills` without a trailing slash. Run `th sync` on the publisher's machine too.

To preview a downloaded version, run `th sync --fetch-only` followed by `th sync --dry-run --json`. Neither creates links. Inspect `data.mappings` after sync or `data.team.mappings` after init. Adopting the Git revision can succeed even if a link needs attention.

| Status | Meaning or next step |
| --- | --- |
| `would_create`, `created`, `ready` | Planned, new or matching link. |
| `conflict`, `blocked` | Existing files and links stay in place. Check the target, parent directories, nested checkouts and permissions. |
| `local_changes`, `source_unavailable` | Compare the local declaration and source type with the adopted version. |
| `check_failed`, `record_failed` | Check the declaration, shared paths and local workspace metadata. Links may already exist after a record failure. |

Rerun `th sync` after resolving a conflict, even if the revision is unchanged. Changing or removing a declaration preserves existing links. The private scan cache in `.git/th/path-mappings.json` remembers verified destinations and exact link text. Automatic discovery skips matching untracked links. Explicitly selecting a link for publication or redirecting it to an unrelated source still triggers a conflict. Review retained links separately before reusing their paths.

## Use a Skill across projects

From an initialized personal or team workspace, run `th skill install` to choose by number. Enter several numbers separated by spaces or commas. Press Enter on an empty line to cancel. For an explicit selection, run these commands in the workspace or use `th --workspace <root> skill install <name>` from another project.

```sh
th skill list
th skill install check-release-notes --dry-run
th skill install check-release-notes
th doctor
```

This creates a user link from `~/.agents/skills/check-release-notes` to the workspace's `.agents/skills/check-release-notes` directory. Open a fresh agent session in another project and verify the source with `th skill show check-release-notes`. The agent can now use this package wherever it loads user Skills. Review the instructions and scripts first. Local edits and future syncs change the linked contents immediately. New Skills added by a sync need a separate install.

For automation, use explicit names or `--all` with `--json`. Check the plan before applying the same selection without `--dry-run`. Install only trusted packages with matching directory and Skill names, regular files and real directories. The official `th` entry is reserved. See [conflicts and recovery](troubleshooting.md#workspace-skill-links) for switching an existing link.

```sh
th skill install --all --dry-run --json
th skill uninstall check-release-notes --dry-run --json
th skill uninstall check-release-notes --json
```

Uninstall requires names or `--all`. It removes only direct user links to this workspace, including links whose packages were deleted. The source files, commits and team membership stay in place. Run it before moving or retiring the workspace. Forgetting a registration leaves links untouched.

## Check a Skill before use

From a workspace root, run `th doctor --skill check-release-notes` or add `--json`. Use `th doctor` to survey the installation. Check the source and any conflicting copies first. A user link to the same directory adds an entry to that source. Different directories with the same name require a choice.

`skills[].readiness` describes static evidence for **that source**. A missing file, missing declared command or conflicting source gives `blocked`. Otherwise the status is `unverified`. No result proves that a business action will succeed. Check the separate [schedule](schedules.md#read-a-check-result) and [team Secrets](secrets.md) reports for the selected workspace. A successful diagnostic command means the inspection completed.

- `references` lists file links and images in `SKILL.md`, literal inline paths under `scripts/`, `assets/` and `references/`, and explicitly named files. The paths use the logical workspace layout. A `package` path starts at `.agents/skills/<name>/`. A `workspace` path is outside that package and its schedule approval. A source outside this checkout cannot borrow its workspace files.
- `tools` checks declared command names against absolute directories in the caller's PATH. An executable file can be present even if its version or login is unsuitable. Scheduled tasks use their own restricted PATH.
- `check` looks for `scripts/check.py` and then `check.py`. An available entry has `executed: false`. Review its code, helper imports, network access and side effects before separately authorizing a run. A Skill can work without a check.
- The inspector leaves links inside a package, nested checkouts and unsafe targets unverified. An external or private target has no displayed path. Remote URLs, section anchors, directory links ending in a slash and code blocks are skipped. Review `issues` for malformed declarations or a partial scan. Each list is bounded to 128 entries.

A maintainer can add two optional, whitespace-separated strings to the usual `SKILL.md` front matter. Use a Markdown link for a file with spaces. Point to files relative to the Skill directory. Commands are bare names, without flags or shell expressions.

```yaml
---
name: release-audit
description: Check a release candidate
metadata:
  th-tools: "python3 git"
  th-files: "scripts/export.py ../../../tools/report.py"
---
```

Here `scripts/export.py` travels inside the Skill when selected. The workspace helper `tools/report.py` needs its own selection if changed. The inspector does not infer arbitrary imports, install tools or run Skill code. Teams can keep their own checks and environment rules.

## Schedule a local check

Use `th schedule list` inside a registered workspace. To test a recurring check, [create a personal task or inspect a shared recipe](schedules.md). Test one run, review its result, then decide whether to approve recurring execution. Use [the user service](schedules.md#manage-the-user-service) to start automatic dispatch.

On macOS the same service handles [desktop messages](agents.md). Run `th agent capabilities` to check your build. This development build lists experimental local and team routes for ChatGPT via Codex, Gemini Desktop and Claude Desktop Code. Check the actual host, account and project before relying on delivery. Approving a schedule grants no permission to wake a conversation.

With the person's approval, register from the original conversation. Use `th agent register NAME --charter "Responsibility"` in Codex or Gemini's native terminal, or [the project MCP server](agents.md#connect-claude-desktop-code-locally) in Claude Desktop Code. For [another computer](agents.md#contact-another-computer), sign in to the intended team and approve an additional team registration on each device. A [background check](independent-check.md) uses its own CLI identity and a separate one-use approval.

## Connect to a team

Starting a new team? Follow the [operator and Owner setup](team-setup.md) first. For an existing team, run `th login`. Type or paste the team URL or invitation link and press Enter. Both appear on screen. Press Enter on an empty line to reuse a single known team. You can also supply the address directly with `th login "<team-url>"`.

Confirm the destination, authorize Google in the browser and check the team and role before accepting an invitation. A pasted second line cannot replace your confirmation. Keep browser callbacks and session credentials private.

Login needs a browser on the same machine, an available loopback port 13315 and a writable home directory. On Linux, install `xdg-open` to launch the browser. Use the existing path or the suggested `th init` command shown after login. You can choose another directory. Keep `--team` for a new team workspace.

`th` saves a [private plaintext session](../SECURITY.md) for each connection under `~/.th/credentials/`. It stays in place when the CLI updates. Current members can reuse the URL without a new invitation.

```sh
th whoami --team example
th init "$HOME/team-work" --team example
cd "$HOME/team-work"
th member list
th status
```

For [Team Secrets](secrets.md), check the separate login or sync result and preview `th run --dry-run -- <program>` from the registered workspace. System variables take priority. The team supplies missing names.

Owners manage invitations and roles. Editors and Owners can publish. Viewers can read and make private edits. Use `th member --help` for membership operations. `th logout --team example` ends the shared local connection's session. Membership and local files remain.

## Manage workspace registrations

Run `th workspace list` to see your registered paths and teams. If you moved an intact workspace, run `th init` at its new path with the original team once the old path is gone.

To remove a path from this machine’s list, run the following with the exact workspace root.

```sh
th workspace forget "$HOME/team-work"
```

Your files, Git history, unfinished work, team membership and sign-in sessions stay intact. Run `th init "$HOME/team-work" --team example` to register an intact checkout again. If a previously registered directory is empty or missing, `th init` offers to start over. See [recovery for people and agents](troubleshooting.md#stale-workspace-registration).

## Review and adopt changes

Run `th sync` to get team updates. If an update affects your recurring Skill tasks, [review them together](schedules.md#after-a-team-update). Use `th sync --dry-run` for an optional preview. In JSON, `would_adopt: null` means the comparison is incomplete. Check `remote_error` for an access or connectivity problem. If the target is available but has yet to be downloaded, fetch it for review. Choose one sync mode per call. To review an exact commit before adopting it, use the following sequence. Supply the full commit ID reported by the fetch.

```sh
th sync --fetch-only
th diff --incoming
th sync --to "$COMMIT"
th status
```

Team `th status` and `th diff` report changes to [default paths and files in the adopted team version](#share-a-tested-change) (`scope` is `shared_paths`). Use `git status` to find other local files and `th diff tools` to inspect a new directory. The client uses the adopted team commit as the base. It folds any remaining committed personal changes into one local commit and preserves the staging and working layers separately when they can be reconciled. Inspect conflicts before trying again. An incomplete Git transfer cannot advance the adopted version.

The local commit created during team alignment uses your configured Git author. Its `Team-Account` message trailer records the active team member's display name, and `Team-Account-ID` records the account ID.

## Share a tested change

From the workspace root, preview a change with `th publish .agents/skills/release-audit/SKILL.md --dry-run`. The Skill impact section describes what a teammate would adopt. A file present on your disk can be missing from the proposed version, or your edits can remain local while the previous team version stays in use. Add necessary paths explicitly and preview again. A warning alone never selects a file or runs a check.

In JSON, `skill_impact` includes packages changed directly and packages referencing a selected dependency. Each entry identifies the change, selected paths, retained local changes, the `unpublished` subset with no file in the proposed tree, deletions, executable files and [static evidence](#check-a-skill-before-use). Tools stay unverified on other machines. The report describes the chosen file versions, including staged content. Saved reviews retain that explanation even after later edits. Only the selected content goes to the service.

Check `schedules.review` for tasks that may pause after adoption if already enabled. The whole Skill package counts, including tests and instructions. A change solely to a workspace helper leaves package approval unchanged. Check `added`, `removed`, invalid recipes and missing or non-executable entries separately. Publication and download grant no execution rights. Recipients decide whether to enable or renew a task after inspecting their own checkout.

Run `th publish` in a terminal to choose files. The picker and `--all` include changes to `AGENTS.md`, `README.md`, `.gitignore`, `repositories.yaml`, files under `docs/` and `.agents/skills/<name>/`, and any file in the adopted team version. Review deletions and supporting files. Use `--staged` or `--worktree` to disambiguate differing versions.

For project documentation, preview with `th publish docs/gateway --dry-run`. Run `th publish docs/gateway` to share that directory or `th publish docs/gateway/README.md` for one file. Other members receive the changes with `th sync`. Keep private drafts in `.local/`. Check that the service and all clients support `docs/` before publishing the first document.

Teams can choose their own files and directories. Upgrade the service and participating clients before sharing the first custom path. Clients through v0.5.1 can reject a team version containing one. From the workspace root, name the new files or a directory to include its contents recursively.

```sh
th publish Makefile tools/checks --dry-run
th publish Makefile tools/checks
```

Teammates receive those files and their executable bits with `th sync`. After adoption, `--all` includes edits and deletions of those exact files. A new sibling, a renamed destination or a file recreated after a shared deletion needs an explicit selection. Staging or committing locally keeps that choice local.

Reserve `.local/` for drafts and `repositories/` for independent checkouts. Both roots and Git metadata stay local even if staged. Share regular files. Links, submodules and files inside nested checkouts are outside the workspace boundary.

Directory selection respects Git ignore rules for untracked files. Older workspaces may ignore `/docs/`, and the template ignores `.agents/` entries outside `skills/`. From the workspace root, check a missing file with `git check-ignore -v docs/gateway/README.md`. To share just that file, stage it with `git add -f -- docs/gateway/README.md` and review `th publish docs/gateway/README.md --staged --dry-run`. Review existing private files before removing an ignore rule. Template fill preserves custom ignore rules.

For one file, try `th publish repositories.yaml`. Check the team, Git author, selected changes and what stays local. Confirm with `y`, press `e` to edit the message or press Enter to cancel. If nothing changed, the command says so and exits successfully.

Configure `user.name` and `user.email` in Git before publishing. The review records the author from this checkout and the service writes it to the published commit. The commit message includes the member's display name in `Team-Account` and the authenticated account ID in `Team-Account-ID`.

On builds offering `--apply`, an authorized job can publish directly with `th publish repositories.yaml --apply --json`. A successful unchanged result includes `"changed": false` and creates no commit. The file is shared in full, including any other edits in it. Use `th publish repositories.yaml --dry-run` to see the change without saving a review.

To decide later, save an exact version. Older clients can require this form for automation. Check the installed `th publish --help` or `unattended_forms` in `th schema publish --json`.

```sh
th publish .agents/skills/check-release-notes --review -m "Check release notes" --json
```

Check the review ID, team, Git author, message, exact changes and remaining files. The `team` alias matches `th whoami`. Check the connection, Workspace and account IDs when you use multiple teams. If `has_personal_commits` is true, local alignment after publication saves the previous `HEAD` under a recovery ref and folds any remaining committed changes into one local commit. Only after approval, set `REVIEW_ID` to the reviewed ID and confirm it. Never substitute a regenerated ID silently.

```sh
th publish --confirm "$REVIEW_ID" --json
```

If the result is uncertain, run [`th status`](troubleshooting.md#an-interrupted-publication). Teammates can use `th sync` to get the changes.

## Check the local service

Install [Cell CLI v0.13.0](https://github.com/opncool/cell-sdk/releases/tag/v0.13.0). The [Cargo workspace](../Cargo.toml) uses the matching public SDK. From the checkout run `make cell-check` and `make dev`. In a second terminal run `make smoke` from the same checkout. Expect HTTP health, method rejection, unknown-path and MCP health checks. Stop the session with Ctrl-C.

Use `make integration` for a two-member local exercise and `make pack` for `apps/th-server/.cell/artifacts/team-harness.tar.gz`. Neither command deploys anything. See the [operator guide](../apps/th-server/README.md) for identity, storage and service configuration.

## Local storage and upgrades

The current client keeps connections in `~/.th/config.json`, registrations in `~/.th/workspaces/index.json` and sign-in sessions in `~/.th/credentials/`. Each checkout keeps its binding and recovery data in `.git/th/`. Personal tasks and approvals live in `~/.th/schedules/`. Logs stay under `~/.th/logs/`. Service state and local message history are under `~/.th/daemon/` and `~/.th/agents/`.

Keep the active `~/.th/` and `.git/th/` records across updates. See [storage recovery](troubleshooting.md#storage-and-cleanup).

## Managed installations

From the checkout, use `sh skills/th/scripts/install.sh` for a managed release and Skill link or `--agents none` for the CLI only. Both use the [native installer](#install-the-native-client).
