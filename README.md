# Team Harness

Team Harness helps you improve the instructions and skills your coding agent uses. Keep a personal workspace offline, or connect to a team and share just the files that solved a problem. Each workspace has its own Git history.

**Source preview, v0.1.0.** Build the CLI from this checkout. The managed installer and standalone Skill launcher require published release assets. No public binary release is available yet.

## Try it

With Git and [rustup](https://rustup.rs/) installed, run these commands from the checkout.

```sh
cargo build --locked --release -p th
export PATH="$PWD/target/release:$PATH"
th init "$HOME/my-harness"
th --workspace "$HOME/my-harness" status
```

Open the new workspace in your coding agent. Give it the [th Skill](skills/th/SKILL.md) and ask it to work on a real task. For example, “Turn my release checklist into a reusable Skill. Try it on a passing example and on a release missing its notes. Keep the changes local.”

- `AGENTS.md` holds everyday instructions. Put reusable workflows, scripts and examples in `.agents/skills/<name>/`.
- `repositories.yaml` describes projects. Team members use their own source access. Project-specific instructions stay with the code.
- `th doctor` shows where your agent can find instructions and skills. `th diff` shows changes. Neither requires a team account.

## Work together

A team runs one [Cell service](apps/th-server/README.md) backed by a dedicated GitHub branch. Members sign in through Cell, review incoming commits and decide when to adopt them. A member can publish one file from a larger local commit. The service records one reviewed change and its receipt in the team's history. The client keeps the remaining personal changes local.

People and agents use the same commands. Agents can inspect `th schema --index --json`, check prerequisites and resume interrupted operations. Sign-in happens in a private terminal. A publication requires confirmation of a specific preview.

[Walkthrough](docs/getting-started.md) · [Command reference](docs/commands.md) · [Recovery](docs/troubleshooting.md) · [Build and test](CONTRIBUTING.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md)

## License

[Apache License 2.0](LICENSE)
