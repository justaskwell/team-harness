# Team Harness

Team Harness is a CLI and a WebAssembly service for sharing coding agent skills, engineering rules, and a catalog of source repositories. The goal is to let people keep their own working environment and choose which improvements to share with their team.

**Early development.** The current `th` binary supports help and version queries. The service exposes a health check over HTTP and MCP. Sign-in, invitations, workspace setup, synchronization, and publishing are planned. There is no installable product release yet.

## Workspace

One [Cargo workspace](Cargo.toml) and one lockfile cover two independently built applications.

| Package | Source | Build | Output |
| --- | --- | --- | --- |
| `th` | [Native CLI](apps/th/) | `make build-cli` | `target/release/th` |
| `th-server` | [Cell service](apps/th-server/README.md) | `make build-server` | `target/wasm32-wasip2/release/th_server.wasm` |

The service depends on the [history](modules/history/) and [publish](modules/publish/) modules. Each application owns its entry point. Run `make architecture` to check the dependency boundaries and write `target/architecture/module-graph.json`.

## Try the CLI

Install [Rust](https://rustup.rs/) with the toolchain specified in [rust-toolchain.toml](rust-toolchain.toml). From the repository root, run

```sh
cargo build --locked --release -p th
./target/release/th --help
./target/release/th --version
```

These commands work without a team account or a running service. The initial client targets are Apple Silicon Macs and x86-64 Linux.

## Run the service locally

The [server](apps/th-server/README.md) builds a single Wasm component with the public [Cell SDK v0.9.0](https://github.com/opncool/cell-sdk/tree/v0.9.0). Install the matching [Cell CLI](https://github.com/opncool/cell-sdk/releases/tag/v0.9.0) and put the `cell` executable on your path. The Make targets also require GNU Make and Python 3.

```sh
make verify
make dev
```

Keep the development session running. In a second terminal at the repository root, run `make smoke`. It checks the HTTP responses and calls the MCP health tool. Stop the development session with Ctrl-C. Use `make pack` to build a local archive without deploying it.

## How sharing will work

A team will maintain skills, rules, and repository descriptions as versioned files. A new member will join by invitation, download the team's history, and fetch business source code separately using their own access. The first integration will target Codex.

For example, a member who fixes a troubleshooting script will be able to preview and publish that file while keeping a draft rule local. A teammate will be able to inspect the change and decide when to adopt it. The service will mediate access to the shared Git history so members do not need credentials for its backing repository.

## License

[Apache License 2.0](LICENSE)
