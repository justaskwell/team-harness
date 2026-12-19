# Team Harness service

The [handler](src/lib.rs) runs as a single ephemeral Cell component built for `wasm32-wasip2`. It exposes team discovery and mediates Git reads and selective publication. Cell verifies the application identity. A dedicated GitHub branch holds the team's resources and publication receipts.

## Configuration

Use a dedicated Cell Space with a default identity Realm, a Google Web application and one business Workspace. The [manifest](cell.json) requests public transport so members can sign in without a shared access secret. Run this component only behind a Cell gateway that strips caller-supplied identity headers and injects verified ones. The application checks the expected Realm, Workspace and current role on every protected request.

| Setting | Storage | Purpose |
| --- | --- | --- |
| `TH_REALM_ID` | Cell variable | Expected application identity realm |
| `TH_WORKSPACE_ID` | Cell variable | Exact team identifier returned during discovery |
| `TH_GITHUB_REPOSITORY` | Cell variable | Dedicated private repository in `owner/name` form |
| `TH_GITHUB_BRANCH` | Cell variable | Official branch, for example `main` |
| `TH_GITHUB_TOKEN` | Cell secret | Repository-scoped credential for Git reads and Git data writes |

Start with a reviewed seed commit. All members can read all ancestors, including deleted files. Keep the branch linear and give only the service write access. A branch rewrite invalidates the assumptions behind verified history and recovery. Keep repository credentials out of client settings and workspaces.

## HTTP behavior

Paths are relative to the service base URL. The [OpenAPI description](_cell/openapi.json) covers the request fields. `GET /health` works without configuration. Other routes require the relevant settings.

| Request | Access | Result |
| --- | --- | --- |
| `GET /health` | Public | Handler status and package version |
| `GET /v1/info` | Public | Only the Space and business Workspace ID |
| `GET /v1/head` | Member | Official branch, head SHA, root tree and history proof |
| `POST /v1/checkpoints` | Member | One page of verified commits, newest first |
| `GET /v1/git/workspace/info/refs?service=git-upload-pack` | Member | Read-only Git protocol v2 discovery |
| `POST /v1/git/workspace/git-upload-pack` | Member | Official refs or a verified single-target pack |
| `POST /v1/publishes` | Owner or Editor | Apply a reviewed selection as one single-parent commit |
| `POST /v1/publishes/lookup` | Member | Resolve an original request against official history |

Use the native client for sign-in and Git transfers. The service only forwards verified wants and common ancestors. Git packs stream through the gateway. An HTTP 200 alone cannot establish that Git received the entire pack.

A new publication returns 201. Repeated confirmations and verified lookups return 200. A 202 result remains unresolved. Keep the original preview and request ID. Follow the returned continuation with the same identity and request details. If credential rotation invalidates a continuation, restart the read from the official head. A verified competing publication returns 409. Handle other errors using `name`, `message` and `data`. The service never returns upstream credentials or raw upstream errors.

## Verification and packaging

[Start a local session](../../docs/getting-started.md#check-the-local-service). From the root, run `make smoke` to exercise HTTP and the `team_harness_health` MCP operation. The [service Skill](_cell/SKILL.md) describes health checks. The official [client Skill](../../README.md) is a separate entry point. Use HTTP for native Git transfers since MCP does not map binary upload-pack requests.

The following checks exercise the application without a live repository or a team account. The last test uses a loopback listener, two disposable homes, a debug CLI, synthetic identities and a local Git repository behind a GitHub REST adapter.

```sh
cargo test --locked -p th-server
cargo build --locked -p th
cargo test --locked -p th-server cli_to_service -- --ignored --nocapture
```

Use `make build-server` for the component and `make pack` for the archive. Review the [build guide](../../CONTRIBUTING.md#workspace) and verify hosted identity, authorization, quotas and real GitHub access independently before deployment.
