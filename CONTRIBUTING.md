# Contributing to Team Harness

Start with [the local walkthrough](docs/getting-started.md). For full development checks install Git, GNU Make and Python 3 in addition to the [pinned Rust toolchain](rust-toolchain.toml). Use Cell CLI v0.9.0 for local service runs and packaging.

## Workspace

One [Cargo workspace](Cargo.toml) and one [lockfile](Cargo.lock) cover two independently built applications.

| Package | Entry | Build from the root | Output |
| --- | --- | --- | --- |
| `th` | [Native CLI](apps/th/src/main.rs) | `make build-cli` | `target/release/th` |
| `th-server` | [Cell service](apps/th-server/README.md) | `make build-server` | `target/wasm32-wasip2/release/th_server.wasm` |

Keep application entry points independent. The service composes the [history](modules/history/) and [publish](modules/publish/) modules. Keep business rules and adapters in the owning module. Declare dependencies in Cargo. The server build runs from the application directory so it shares [release settings](apps/th-server/.cargo/config.toml) with Cell.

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
