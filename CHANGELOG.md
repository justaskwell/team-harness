# Changelog

## Unreleased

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
