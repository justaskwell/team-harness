# Contributing to Team Harness

Start with [the local walkthrough](docs/getting-started.md). For full development checks install Git, GNU Make and Python 3 in addition to the [pinned Rust toolchain](rust-toolchain.toml). Use Cell CLI v0.9.0 for local service runs and packaging.

## Workspace

One [Cargo workspace](Cargo.toml) and one [lockfile](Cargo.lock) cover two independently built applications.

| Package | Entry | Build from the root | Output |
| --- | --- | --- | --- |
| `th` | [Native CLI](apps/th/src/main.rs) | `make build-cli` | `target/release/th` |
| `th-server` | [Cell service](apps/th-server/README.md) | `make build-server` | `target/wasm32-wasip2/release/th_server.wasm` |

Keep application entry points independent. The service composes the [history](modules/history/) and [publish](modules/publish/) modules. Keep business rules and adapters in the owning module. Declare dependencies in Cargo. The server build runs from the application directory so it shares [release settings](apps/th-server/.cargo/config.toml) with Cell.

## Design commands for coding agents

People and agents use the same executable and permissions. The [development build](docs/getting-started.md#check-the-cli) currently supports help and version queries. Apply these conventions as commands are added.

- Keep task guidance in the official `th` Skill. Generate help and the machine-readable command schema from the same definitions. Describe required inputs, effects, prerequisites and recovery options.
- Provide explicit arguments for interactive choices. With `--non-interactive` or `--json`, return promptly when a decision or personal sign-in is needed. Avoid opening a browser or prompting through a subprocess.
- Keep JSON output parseable on its own, including failures. Put progress on stderr. Give callers stable exit codes, blockers and the evidence needed to verify an operation or resume it safely. A readiness check grants no permission to write.
- Exercise a real task in a fresh agent session. Check both success and interruption. For a write with an uncertain outcome, verify the original request before repeating it.

For client distribution changes, test standalone Skill installation and the copy packaged with the CLI. Check first use, offline reuse, concurrent updates and failed downloads. Verify that an upgrade preserves independent Skills, personal edits and outstanding requests.

## Verify a change

Run `make verify` at the repository root. It checks the dependency graph, formatting and Clippy, runs tests and builds both applications. The following targets isolate common problems.

| Command | Scope |
| --- | --- |
| `make architecture` | Check workspace boundaries and write `target/architecture/module-graph.json` |
| `make fmt-check` | Check formatting without rewriting files |
| `make check` | Run native and Wasm Clippy checks |
| `make test` | Run the workspace tests |
| `make build` | Build both release targets |

After a service change, keep the HTTP behavior, OpenAPI operation and health guidance consistent. Run [the local smoke checks](docs/getting-started.md#check-the-local-service) and `make pack`. Include the platform, observed result and any remaining limitations in the change description. Use synthetic examples and omit credentials and private project details. See [security reporting](SECURITY.md) for sensitive issues.
