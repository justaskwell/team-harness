# Team Secrets

Use the same program in two team workspaces with different credentials. Each team has one table. The registered checkout selects it. An Owner or Editor can read, set, delete and use all entries. A Viewer can inspect a Skill's approved declarations and any reported gaps.

## Run a trusted program

The operator first [configures the team service](../apps/th-server/README.md#team-secrets). Follow [Connect to a team](getting-started.md#connect-to-a-team) on each machine. Sign in with `th login` and initialize a team workspace if needed. The key is delivered automatically after a successful role check. There is no separate password, manual key exchange or device approval.

From the registered team workspace, enter the value privately and review the whole list before launching a program.

```sh
th secret set ISSUES_TOKEN
th secret list
th run --dry-run -- python3 tools/count.py
th run -- python3 tools/count.py
```

**A program can read and send every injected value.** This includes its libraries, plugins, agents, tools and descendants. Only use trusted programs and teams that can share the whole table. Use a fresh terminal when switching teams. A shell launched with Secrets keeps its environment even after a directory change or sign-out.

- Use `th --workspace <registered-root> run -- <program> [args...]` to choose a different team. A personal or unregistered workspace cannot supply Secrets.
- **System environment values take priority.** An existing value wins, including an empty string. Only unset names receive values from the team. Other system variables remain available. Editing or deleting a team entry leaves the calling shell unchanged.
- Preview reports the team, revision and last check. In JSON, `names` lists team entries and `collisions` lists names where the system wins. For example, `ISSUES_TOKEN= th run -- python3 tools/count.py` passes an empty token. Use `env -u ISSUES_TOKEN th run -- python3 tools/count.py` to use the team's token for just that launch.
- Arguments after `--` go directly to the program. Direct execution preserves the current directory, terminal, streams, signals and exit status. The program can still print values. Use `th --json run -- <program>` for one machine-readable outcome with child output suppressed.
- Every launch verifies and decrypts the local copy in memory. Already running programs retain their original environment. No background Secrets service is needed.

## Manage the table

Run these commands in the team workspace. Check the displayed team and affected tasks before confirming a write or deletion. Other computers see a change after `th sync`.

| Goal | Command | Effect |
| --- | --- | --- |
| View names and freshness | `th secret list` | Keeps values hidden. A Viewer receives the declaration report only |
| View all values | `th secret list --show` | Displays the team and revision followed by one `NAME=value` per line. Line breaks and tabs are escaped |
| View one value | `th secret get ISSUES_TOKEN` | Displays the stored value alone, preserving line breaks and tabs |
| Add or rotate | `th secret set ISSUES_TOKEN` | Reads a hidden line. Reusing a name updates that entry in place |
| Remove | `th secret delete ISSUES_TOKEN` | Confirms team-wide removal. Recreating the name creates a different entry |
| Refresh | `th sync` | Reports the Secrets and Git outcomes separately. Preview and fetch-only modes skip the Secrets refresh |

**Both value commands display plaintext immediately without confirmation.** Only Owners and Editors can use them. Turn off recording and screen sharing first. They read the team's local snapshot even if your shell defines the same variable. Both require a private terminal and reject redirected input or output, `--json` and `--non-interactive`. Use `th secret list --json` for a report without values.

Authorized automation can pipe exact UTF-8 bytes to `th secret set ISSUES_TOKEN --stdin --apply` or use `th secret delete ISSUES_TOKEN --apply`. A trailing newline in the stream is part of the value. Keep values out of arguments, shell history, chat, Git and logs. An empty value is valid. NUL is rejected. Use portable environment names up to 128 ASCII characters. Shell, loader and Team Harness control names are [reserved](../crates/th-secrets/src/lib.rs).

The service accepts up to 128 entries, 32 KiB per value and 36 KiB for the serialized table including entry metadata and JSON escaping. An oversized edit leaves the old revision intact. The operating system can also limit the total size of arguments and environment.

A write requires verified online access and the revision that you reviewed. On conflict, sync and review the latest table before making a fresh decision. After an interrupted response, the CLI checks the original operation once. Only a matching operation ID on the next revision confirms the write. If the outcome remains unknown, sync and inspect the team state before repeating anything. If a write succeeded but the local update failed, fix local storage and sync. Do not repeat the write.

## Skills and scheduled checks

A Skill can suggest a direct command or declare required names in `.agents/skills/<skill>/secrets.yaml`. Publish the declaration through the normal team review. It contains names only.

```yaml
required: [ISSUES_TOKEN, REPORT_KEY]
```

Run `th doctor --skill <name>` to check approved requirements and known gaps. The next accepted edit by an Owner or Editor includes the declarations from the adopted team commit. A Viewer can see reported missing names when the local declarations match that report. Before the first adoption, `th secret list` reports `status: unknown` with an empty declaration list and `missing: null` for a Viewer. Run `th sync` to adopt the team files. A fetch alone leaves the report unknown. A changed declaration may also have unknown status until the next report. A private edit in a checkout cannot query arbitrary names. The declaration does not filter the environment.

Use [local schedules](schedules.md) to review a one-time run and a recurring job independently. From the registered workspace, for a Skill declaring the corresponding task, run

```sh
th schedule run issue-watch/check --with-secrets
th schedule enable issue-watch/check --with-secrets
```

Ordinary schedules receive no team entries. Approved jobs fill missing names in the scheduler's restricted environment. Its existing values take priority. Adding, removing or recreating an entry, changing reviewed code or losing team access invalidates the prior approval. Review the affected job separately, even after a sync with no Git changes. An in-place rotation keeps the approval. Create a new entry for changes in purpose or authority.

## Offline access and recovery

The client keeps one encrypted table outside Git under `~/.th/secrets/` and the matching key in macOS Keychain or Linux Secret Service. Linux needs `/usr/bin/secret-tool` from libsecret tools and an accessible user D-Bus session. Keep the key store unlocked for background checks. The scheduler skips a locked occurrence without a dialog or catch-up. Confirm that the user session and key store remain accessible after restarting or upgrading.

| Observation | Action |
| --- | --- |
| Login succeeded and Secrets are unavailable | Check the connection and unlock the OS key store, then run `th sync`. This also works after signing back in. A first launch requires a complete matching pair. Ask the operator to check the service configuration if the download still fails |
| Team service is offline | Use the last verified copy for reads and launches. Remote freshness is unknown. Wait for connectivity before editing |
| Local key missing, locked or snapshot unreadable | Unlock the OS store and sync. An absent or invalid pair stops the launch even if the shell contains the same names |
| macOS Keychain is unlocked but an upgraded client reports `SECRETS_KEYSTORE_LOCKED` | Keychain may deny a differently signed binary access to the previous item. Run `th sync` online from the affected workspace with the new client, then check `th schedule status <task>`. Keep Keychain access controls in place. Until access returns, launches requiring Secrets stay blocked |
| Session invalid | Sign in again. A network outage alone does not revoke cached access |
| Removed, demoted or signed out | Local delivery stops when the change is known. After signing out, sign in again before syncing Secrets. A later grant requires a fresh schedule review |

**When access ends**, remove or demote the member, revoke affected sessions and rotate credentials with their issuers. Review the locally known names and any older credentials. An offline computer can retain the previous table. Deleting an entry or changing the table key cannot recall previously delivered values. Confirm old credentials are rejected at the issuer.

The [service operator](../apps/th-server/README.md#team-secrets) can potentially read all team values. Protect the deployment, key backups, account sessions and devices. See [security considerations](../SECURITY.md).
