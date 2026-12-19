# Team Harness service

The [HTTP handler](apps/team-harness/src/lib.rs) is a single Wasm component built for `wasm32-wasip2`. Cell manages the listener and request lifecycle. The checked-in [manifest](apps/team-harness/cell.json) uses private access and an ephemeral instance per request.

## Health check

`GET /health` returns HTTP 200 with the handler status and package version. For example, version 0.1.0 returns

```json
{"status":"ok","version":"0.1.0"}
```

Other methods on this path return 405 with `Allow: GET`. Unknown paths return 404. A successful health check only confirms that the handler responded. It does not check a team identity, permissions, or Git connectivity.

The archive includes the [OpenAPI description](apps/team-harness/_cell/openapi.json) and [health skill](apps/team-harness/_cell/SKILL.md). The corresponding MCP tool is `team_harness_health`.

## Local checks

Follow the [root setup instructions](../README.md#run-the-service-locally). Run the following commands from the repository root.

| Command | Result |
| --- | --- |
| `make verify` | Check module boundaries and formatting, run Clippy and tests, and build the CLI and Wasm component. |
| `make dev` | Start a local private Cell session managed by the Cell CLI. |
| `make smoke` | Check HTTP 200, 405, and 404 responses plus MCP discovery and invocation against the running session. |
| `make pack` | Write `server/apps/team-harness/.cell/artifacts/team-harness.tar.gz` locally. |

The service currently needs no database or repository access. The [Cargo workspace](Cargo.toml) reserves separate modules for [history](modules/history/src/lib.rs) and [publishing](modules/publish/src/lib.rs). Neither module exposes a business endpoint yet.
