# Team Harness

Team Harness is a local-first toolkit for people who work with coding agents. Its goal is to let you describe a task in everyday language, improve the instructions and skills you use and share selected changes with a team.

**Early development.** The native `th` executable currently prints help and version information. A separate WebAssembly service answers a health check over HTTP and MCP. There is no installable release yet. The installer, official `th` Skill, automatic updates and team commands are planned for the first release.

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

## How the first release will work

**Start with the `th` Skill.** Once you install it for your coding agent, you can describe what you want to do. The Skill’s launcher will find an existing client or download and verify the native executable on first use. If you prefer a terminal, the CLI package will include the same Skill.

For example, you might ask your agent to “share my fix to the sign-in diagnostic script and keep my other edits here.” The agent will check your access, find the script and show exactly what would change. Once you approve the preview, it can publish that version and verify the receipt. Your draft changes to `AGENTS.md` stay local. A teammate can inspect the fix and decide when to adopt it.

The agent will use the installed CLI to discover commands, check prerequisites and run authorized steps without interactive prompts. You handle personal sign-in and decide what to share. After an interruption, a new session can check what happened before trying again.

Managed installations will prepare updates in the background and switch the CLI and its bundled Skill together on a later launch. Independently installed Skills keep their own update path. You will also be able to disable automatic updates or request one explicitly. Updating the client leaves team resources and code checkouts alone.

## What a workspace contains

The planned workflow lets you work offline in a personal workspace or join a team. Both kinds of workspace use the same conventions.

- `AGENTS.md` sets everyday expectations and points to relevant skills.
- Skills package task-specific guidance in `SKILL.md` alongside any references, scripts and examples.
- `repositories.yaml` describes the code repositories available to explore.

Project-specific instructions stay with the code. Each member uses their own source access. Codex is the first integration target.

## License

[Apache License 2.0](LICENSE)
