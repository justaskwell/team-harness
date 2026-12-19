# Team Harness

Team Harness is a local-first toolkit for people who work with coding agents. Its goal is to help you improve the instructions and skills you use on real tasks and share selected changes with a team.

**Early development.** The native `th` executable currently prints help and version information. A separate WebAssembly service answers a health check over HTTP and MCP. There is no installable product release yet.

## Try it locally

Install [Rust with rustup](https://rustup.rs/) and Git. From the repository root, build the CLI and inspect the commands available in this checkout.

```sh
cargo build --locked --release -p th
./target/release/th --help
./target/release/th --version
```

The [toolchain file](rust-toolchain.toml) selects the compiler and components. A first build downloads dependencies. Running the CLI needs no team account or service. The initial client targets are Apple Silicon Macs and x86-64 Linux.

- [Run the CLI and service locally](docs/getting-started.md)
- [Inspect the health endpoint and MCP tool](apps/th-server/README.md)
- [Diagnose local setup failures](docs/troubleshooting.md)
- [Build, test and contribute](CONTRIBUTING.md)
- [Report a security concern](SECURITY.md)

## The intended workflow

Imagine that a diagnostic script misses an intermittent sign-in failure. You fix it locally, test the case and share the updated skill while keeping a draft change to `AGENTS.md` private. A teammate can review the fix and decide when to use it in a fresh coding session.

In the planned workflow, you can work independently or join a team. Both kinds of workspace use the same conventions.

- `AGENTS.md` sets everyday expectations and points to relevant skills.
- Skills package task-specific guidance in `SKILL.md` alongside any references, scripts and examples.
- `repositories.yaml` describes the code repositories available to explore.

Project-specific instructions stay with the code. Each member uses their own source access. Codex is the first integration target.

Personal setup, sign-in, invitations, synchronization and selective publication are still under development. The current service is suitable for local health checks only.

## License

[Apache License 2.0](LICENSE)
