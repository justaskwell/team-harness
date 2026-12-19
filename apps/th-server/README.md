# Team Harness health service

The [handler](src/lib.rs) runs as a single `wasm32-wasip2` component. Cell owns the listener and request lifecycle. The [manifest](cell.json) uses the default Cell name `team-harness`, private transport and ephemeral execution. The current handler requires no database or repository access.

## HTTP behavior

[Start a local session](../../docs/getting-started.md#check-the-local-service). The Cell CLI supplies local transport credentials. The following responses describe requests that reach the handler.

| Request | Status | Result |
| --- | --- | --- |
| `GET /health` | 200 | Handler status and running package version |
| Another method at `/health` | 405 | `method_not_allowed` with `Allow: GET` |
| Any other path | 404 | `not_found` |

A successful response from version 0.1.0 looks like this.

```json
{"status":"ok","version":"0.1.0"}
```

Handler errors use JSON fields `name`, `message` and `data`. A transport rejection may occur before the handler runs. Health confirms the handler responded. It says nothing about identity, access to a team or Git connectivity.

## MCP and packaging

Cell exposes the health operation as `team_harness_health`. The package includes the [OpenAPI description](_cell/openapi.json) and [`team-harness-health` Skill](_cell/SKILL.md) for this check. The [planned `th` Skill](../../README.md#how-the-first-release-will-work) will help coding agents use the native client.

From the root, `make smoke` exercises the HTTP cases and the MCP operation against `make dev`. Use `make build-server` for the component and `make pack` for the archive. The [build guide](../../CONTRIBUTING.md#workspace) explains the two targets and shared checks.
