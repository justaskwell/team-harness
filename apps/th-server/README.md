# Team Harness service

The [handler](src/lib.rs) runs as a single ephemeral Cell component built for `wasm32-wasip2`. It exposes team discovery, mediates Git reads and selective publication, and delivers encrypted team Secrets to eligible members. Cell verifies the application identity. A dedicated GitHub branch holds the team's resources and publication receipts.

Start with the [operator walkthrough](../../docs/team-setup.md) to establish the first Workspace Owner, initialize the private branch and verify access.

## Publication validation

Before rolling out stricter validation, check the complete official tree read-only at the current head using the candidate [resource rules](../../crates/th-resources/src/lib.rs). Recheck after any head or rule change. Resolve invalid resources separately before deployment. The service reserves the `Team-Harness-` prefix, `Team-Account` and `Team-Account-ID` in submitted messages, including mixed case and indented lines.

Clients freeze their local Git name and email as the commit author and obtain the team display name from their authenticated account profile. The service writes that display name in `Team-Account`, derives `Team-Account-ID` from the authenticated session, and records Team Harness as the committer. Receipt lookup uses the original author and display name. Older requests retain their original author and trailer format.

The CLI and service reject paths over 4096 bytes, components over 255 bytes and paths deeper than 128 components. They check case and NFC collisions, complete Skill packages, matching metadata and canonical catalog entries. Each repository name component must start without a dot or dash and must not end in `.git`.

The service reads each distinct retained Skill entry and catalog blob by its official Git object ID, including mode-only changes. No retained asset reads are needed. The extra reads share an eight-second upstream timeout within the component's ten-second wall limit. Measure publication latency and upstream quota use on a representative isolated tree before deployment. Failure to verify a retained object prevents publishing.

## Configuration

Use a dedicated Cell Space with a default identity Realm, a Google Web application and one business Workspace. The [manifest](cell.json) requests public transport so members can sign in without a shared access secret. Run this component only behind a Cell gateway that strips caller-supplied identity headers and injects verified ones. The application checks the expected Realm, Workspace and current role on every protected request.

| Setting | Storage | Purpose |
| --- | --- | --- |
| `TH_REALM_ID` | Cell variable | Expected application identity realm |
| `TH_WORKSPACE_ID` | Cell variable | Exact team identifier returned during discovery |
| `TH_GITHUB_REPOSITORY` | Cell variable | Dedicated private repository in `owner/name` form |
| `TH_GITHUB_BRANCH` | Cell variable | Official branch, for example `main` |
| `TH_GITHUB_TOKEN` | Cell secret | Repository-scoped credential for Git reads and Git data writes |
| `TH_SECRETS_KEK` | Cell secret | Dedicated key wrapping the team's data keys. Required for [team Secrets](#team-secrets) |

The service discovers the Space from Cell and advertises the configured Workspace. The CLI discovers compatible applications directly through Cell.

## HTTP behavior

Paths are relative to the service base URL. The [OpenAPI description](_cell/openapi.json) lists operations exposed for discovery. The native [Secrets protocol](#team-secrets) uses HTTPS directly. `GET /health` works without configuration. Other routes require the relevant settings.

| Request | Access | Result |
| --- | --- | --- |
| `GET /health` | Public | Handler status and package version |
| `GET /v1/info` | Public | Only the Space and business Workspace ID |
| `GET /v1/secrets` | Member | Current team table and key for an Owner or Editor. A Viewer receives approved declaration status only |
| `POST /v1/secrets` | Owner or Editor | Apply one conditional table change and return the accepted revision |
| `GET /v1/head` | Member | Official branch, head SHA, root tree and history proof |
| `POST /v1/checkpoints` | Member | One page of verified commits, newest first |
| `GET /v1/git/workspace/info/refs?service=git-upload-pack` | Member | Read-only Git protocol v2 discovery |
| `POST /v1/git/workspace/git-upload-pack` | Member | Official refs or a verified single-target pack |
| `POST /v1/publishes` | Owner or Editor | Apply a reviewed selection as one single-parent commit |
| `POST /v1/publishes/lookup` | Member | Resolve an original request against official history |

Use the native client for sign-in and Git transfers. The service only forwards verified wants and common ancestors. Git packs stream through the gateway. An HTTP 200 alone cannot establish that Git received the entire pack.

A new publication returns 201. Repeated confirmations and verified lookups return 200. A 202 result remains unresolved. Keep the original preview and request ID. Follow the returned continuation with the same identity and request details. If credential rotation invalidates a continuation, restart the read from the official head. A verified competing publication returns 409. Handle other errors using `name`, `message` and `data`. The service never returns upstream credentials or raw upstream errors.

## Team Secrets

Provide a fresh, random 32-byte key encoded as standard padded Base64 in the deployment's `TH_SECRETS_KEK` Cell secret. Use a distinct key per deployment and keep it separate from the GitHub credential, source, build and encrypted backup. Use HTTPS with verified Cell identity, disable request and response body capture, and restrict control of the deployment. Its operator can potentially read every team value. Keep Secrets requests outside the public OpenAPI operations because Cell can expose them through MCP.

The [handler](src/secrets.rs) uses the verified Workspace's standard KV partition and a single persistent record, `team-harness/secrets/v1`. Every accepted write generates a fresh data key. The [shared library](../../crates/th-secrets/src/lib.rs) uses AES-256-GCM with fresh 96-bit nonces to encrypt the table and wrap its data key separately. The table authenticates the Workspace and revision. The key envelope additionally authenticates the last writer, operation ID and approved declarations. The encrypted table contains entry names, values and stable entry IDs. Rotation preserves the ID. Deletion and recreation generate a new ID.

**Recovery.** The operator must preserve both the encrypted record and the corresponding wrapping key. Replacing the configured key alone makes the current table unreadable. Restore the matching key if configuration was changed accidentally. Validate a backup in an isolated environment before recovery. Keep client traffic paused until membership, key access, the restored revision and any later changes have been checked. A missing KV record is interpreted as a new table. Avoid deleting it during maintenance. Replacing a compromised wrapping key requires a planned migration of the existing envelope. Rotate previously exposed credentials at their issuers.

### Native protocol

Requests use the same authenticated application session and Workspace as Git operations. Both methods reject query parameters. Responses use `Cache-Control: no-store`. Restrict access to response bytes and never log them.

- `GET /v1/secrets` accepts no body. A new team starts at revision `"0"`. The first eligible read initializes it with a conditional create. A Viewer can read the empty report without initializing storage.
- `POST /v1/secrets` accepts one JSON object. Required fields are a fresh `operation_id` (1–128 ASCII letters, digits, underscores or hyphens), `expected_revision` (the exact decimal string from the last verified response), `action` (`set` or `delete`) and `name`. Send `value` as a UTF-8 string for `set` only. Empty strings and embedded newlines are preserved. Deleting an absent entry fails.
- The optional `declarations` array replaces the entire list of approved names visible to Viewers. Review it before disclosure. Omitting it preserves the previous list. An empty array clears that list. The service computes `missing` against the same verified revision on each read. A declared entry with an empty value is present.
- Use up to 128 distinct entries and 128 distinct declarations. Names match `[A-Za-z_][A-Za-z0-9_]*` up to 128 bytes, subject to [reserved launch controls](../../crates/th-secrets/src/lib.rs). A value allows up to 32 KiB with no NUL. The complete encoded table, including entry IDs, names and JSON escaping, must fit 36 KiB. These application limits keep updates within the component's execution budget. The POST body limit is 384 KiB.
- A successful read or write returns HTTP 200 with `workspace_id`, `account_id`, `role`, `revision`, `declarations` and `missing`. A Viewer gets exactly those fields. Owners and Editors also receive `snapshot` and `key` as standard padded Base64, plus `last_request_id` for their own most recent write if it is still the current revision, otherwise `null`. Authenticate the complete pair before use. Cached copies may outlive membership. Membership checks and conditional KV writes are separate operations.

**Concurrency.** The service checks the client's base revision and commits against the exact opaque KV version it read. On a lost response, read the current revision as the same account. A matching operation ID on the expected successor confirms acceptance. If another operation has advanced the table, the old outcome can remain unknown. Preserve that uncertainty and review the current state before a new write.

| HTTP status | Meaning |
| --- | --- |
| 400 `invalid_request` | Malformed change or invalid name, value or declarations |
| 401 `login_required` | No verified application identity reached the handler |
| 403 `access_denied` | Realm, Workspace or membership check failed, or a Viewer attempted a write |
| 404 `secret_not_found` | The requested deletion target is absent |
| 409 `secrets_conflict` | Refresh the table and review the change before resubmitting |
| 413 `size_limit` | Request or table exceeds its budget |
| 503 `configuration_missing` or `secrets_unavailable` | Configuration, storage or integrity verification failed |
| 503 `secrets_write_unknown` | The service could not confirm the original write by reading it back |

## Verification and packaging

[Start a local session](../../docs/getting-started.md#check-the-local-service). From the root, run `make smoke` to exercise HTTP and the `team_harness_health` MCP operation. The [service Skill](_cell/SKILL.md) describes health checks. The official [client Skill](../../skills/th/SKILL.md) is a separate entry point. Use HTTP for native Git transfers since MCP does not map binary upload-pack requests.

The following checks exercise the application without a live repository or a team account. The loopback tests use disposable homes, a debug CLI, synthetic identities, a conditional in-memory KV adapter and a local Git repository behind a GitHub REST adapter.

```sh
cargo test --locked -p th-server -p th-secrets
cargo build --locked -p th
cargo test --locked -p th-server cli_to_service -- --ignored --nocapture
```

### Local Cell acceptance

From the repository root, run `make cell-check` and populate the pinned Cargo cache with the normal workspace build. Then run `python3 -B scripts/secrets_cell.py`. Set `CELL` to the Cell executable if needed. The [test](../../scripts/secrets_cell.py) builds offline in a temporary directory, generates its own key and identities, and restarts the same local Workspace with Owner, Editor and Viewer roles. It checks the size limits, ciphertext, private names, a concurrent write race and Viewer restrictions. Each role starts a new local session. Verify in-flight membership changes on an isolated deployment before rollout.

### Independent deployment

Complete [team setup](../../docs/team-setup.md#configure-and-deploy) with the intended operator account. Verify the Realm, Workspace, branch, transport and deployment budget. The manifest requests a 4 MiB buffered message, a 32 MiB stream and 32 MiB of memory. A publication must fit as a complete encoded request.

Set `SPACE` and `CELL_NAME` to the target values. Pack from the source root and inspect the archive digest. Deploy only after checking the target, the previous version and rollback plan.

```sh
ARTIFACT="apps/th-server/.cell/artifacts/$CELL_NAME.tar.gz"
python3 scripts/release_build.py cell pack --manifest-dir apps/th-server --cell "$CELL_NAME" --output "$ARTIFACT"
cell deploy --space "$SPACE" --cell "$CELL_NAME" "$ARTIFACT"
cell cell get --space "$SPACE" "$CELL_NAME" --json
```

Compare the active Wasm digest and effective limits with the package. Follow the [Owner checks](../../docs/team-setup.md#verify-before-inviting-anyone) before issuing invitations or publishing. To recover from a bad rollout, restore a verified service version or disable access during investigation. Preserve the team's Git history.

Use `make build-server` for the component and `make pack` for the archive. Review the [build guide](../../CONTRIBUTING.md#workspace) and verify hosted identity, authorization, quotas and real GitHub access independently before deployment.
