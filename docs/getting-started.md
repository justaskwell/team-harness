# Using Team Harness

## Check the CLI

Start with Git, a configured Git identity and [rustup](https://rustup.rs/). Team adoption needs Git with `merge-tree --write-tree --merge-base`. Use the [pinned toolchain](../rust-toolchain.toml) from the checkout. The first build downloads dependencies.

```sh
cargo build --locked --release -p th
export PATH="$PWD/target/release:$PATH"
th --version
th schema --index --json
th doctor --json
```

The PATH change lasts for this shell. The [client Skill](../skills/th/SKILL.md) works with the built binary. Point your coding agent to it or install the `skills/th` folder in a free slot under `~/.agents/skills/`. Preserve an existing entry. Start a fresh agent session and ask which copy it found.

## Start offline

Use a new or empty directory. With no `--team`, initialization always creates a personal workspace.

```sh
th init "$HOME/my-harness"
cd "$HOME/my-harness"
th status
th skill list
th workspace list
```

Ask your agent to add a Skill to `.agents/skills/check-release-notes/SKILL.md`. Include YAML front matter with a name and description. Add a reference or a script next to the Skill if needed. Run a passing example and a failing example before keeping the change.

```sh
th skill search release
th skill show check-release-notes
th diff
```

Use Git to commit changes locally. Keep everyday guidance in `AGENTS.md`. For a code project, `th repo add owner/name` records a GitHub project in `repositories.yaml`. Read the catalog with `th repo list` or `th repo search <keyword>`. Use `th repo ensure owner/name` to obtain a checkout and `th repo sync owner/name` for an explicit update. These operations use your own GitHub CLI and Git access. Removing a catalog entry leaves the checkout on disk.

## Connect to a team

Get the HTTPS service URL from the team operator. In a private terminal run `th login` and enter the URL or private invitation when prompted. Confirm the destination, then authorize Google in the browser. Verify the requested team and role before accepting an invitation. Keep the URL fragment, browser callback and credentials private.

Login needs a browser on the same machine, an available loopback port 13315 and a writable home directory. On Linux, install `xdg-open` to launch the browser. Use the team alias from the login result.

`th` saves a [private plaintext session](../SECURITY.md) for each connection under `~/.th/credentials/`. It stays in place when the CLI updates. If you previously signed in using a system credential store, sign in once per account with the team URL. Your aliases and workspaces remain registered. Current members can reuse the URL without a new invitation.

```sh
th whoami --team example
th init "$HOME/team-work" --team example
cd "$HOME/team-work"
th member list
th status
```

Owners manage invitations and roles. Editors and Owners can publish. Viewers can read and make private edits. Use `th member --help` for membership operations. `th logout --team example` ends the shared local connection's session. Membership and local files remain.

## Review and adopt changes

Use `th sync --dry-run` to inspect the next step or `th sync` to fetch and adopt. In JSON, `would_adopt: null` means the comparison is incomplete. Check `remote_error` for an access or connectivity problem. If the target is available but has yet to be downloaded, fetch it for review. Choose one sync mode per call. To review an exact commit before adopting it, use the following sequence. Supply the full commit ID reported by the fetch.

```sh
th sync --fetch-only
th diff --incoming
th sync --to "$COMMIT"
th status
```

Team `th status` and `th diff` report changes within the shared resource paths (`scope` is `shared_paths`). Use `git status` to check other local files as well. The client uses the adopted team commit as the base. It folds any remaining committed personal changes into one local commit and preserves the staging and working layers separately when they can be reconciled. Inspect conflicts before trying again. An incomplete Git transfer cannot advance the adopted version.

## Share a tested change

Run `th publish` in a terminal to choose files. Explicit paths select files or directories. `--all` selects every eligible change. Eligible paths are `AGENTS.md`, `README.md`, `.gitignore`, `repositories.yaml` and files under `.agents/skills/<name>/`. Review deletions and supporting files. Use `--staged` or `--worktree` to disambiguate differing versions.

An agent can prepare a preview without submitting it.

```sh
th status --for publish --json
th diff --json
th publish .agents/skills/check-release-notes --dry-run -m "Check release notes" --json
```

Review the preview ID, team, message, exact changes and remaining files. The `team` alias matches `th whoami`. Check the connection, Workspace and account IDs when you use multiple teams. If `has_personal_commits` is true, local alignment after publication saves the previous `HEAD` under a recovery ref and folds any remaining committed changes into one local commit. Only after approval, set `PREVIEW_ID` to the reviewed ID and confirm it. Never substitute a regenerated ID silently.

```sh
th publish --confirm "$PREVIEW_ID" --json
th status --json
```

If the result is uncertain, use [receipt recovery](troubleshooting.md#an-interrupted-publication). Have another member fetch, review and test the change in a clean session.

## Check the local service

Install [Cell CLI v0.13.0](https://github.com/opncool/cell-sdk/releases/tag/v0.13.0). The [Cargo workspace](../Cargo.toml) uses the matching public SDK. From the checkout run `make cell-check` and `make dev`. In a second terminal run `make smoke` from the same checkout. Expect HTTP health, method rejection, unknown-path and MCP health checks. Stop the session with Ctrl-C.

Use `make integration` for a two-member local exercise and `make pack` for `apps/th-server/.cell/artifacts/team-harness.tar.gz`. Neither command deploys anything. See the [operator guide](../apps/th-server/README.md) for identity, storage and service configuration.

## Managed installations

The [standalone launcher](../skills/th/scripts/th.sh) requires an available release for first use. Once assets are published, use `sh skills/th/scripts/install.sh --agents codex` for a managed client and Skill link or `--agents none` for the CLI only. The installer checks the platform archive against its release checksum. It preserves independent Skills and leaves shell profiles alone. Invoke `~/.th/bin/th` directly or add its directory to PATH.

Eligible managed operations can prepare an update in the background at most once an hour. A later launch activates the prepared CLI and Skill together. Use `TH_AUTO_UPDATE=0` to suppress both steps. CI should use a pinned preinstalled binary. `th update --json` requests an explicit update on a managed installation. It does not sync team resources or code.
