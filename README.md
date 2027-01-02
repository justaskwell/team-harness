# Team Harness

Keep the instructions and skills your coding agent uses in a personal Git workspace. When a fix proves useful, review exactly what to share. A teammate can inspect that version, adopt it and run the same check while keeping their own work.

ChatGPT Desktop, Gemini Desktop and Claude Desktop can each lead or [continue work in the same project](docs/getting-started.md#continue-in-another-desktop). Start with the workspace README and `AGENTS.md` wherever the checkout is available. Use `th doctor` to locate existing project guidance and Skill sources without importing a conversation.

## Start with the th Skill

Open the [official Skill](skills/th/SKILL.md) directly from a trusted checkout or use the [native client](docs/getting-started.md#install-the-native-client). For a Codex installation with the [Skills CLI](https://github.com/vercel-labs/skills), run the command below. The launcher can install the native client on first use with your permission. You need Git and an internet connection for the first download. Subsequent personal work runs offline.

```sh
npx skills add justaskwell/team-harness --skill th -g -a codex
```

Open a fresh agent session and ask for a concrete result.

> Set up a personal workspace at ~/my-harness. Turn my release checklist into a reusable Skill. Test it on one passing example and one missing the release notes. Keep the changes local.

For a terminal-first setup, see [install the native client](docs/getting-started.md#install-the-native-client). The macOS arm64 and Linux x86-64 packages include the same Skill. You can also [build from a checkout](docs/getting-started.md#build-from-source).

## Work together

- **Local work.** Keep project documents in `docs/<project>/`. Put everyday instructions in `AGENTS.md`, reusable workflows in `.agents/skills/` and GitHub project references in `repositories.yaml`. Use `th doctor` to find the actual sources.
- **One workspace template.** Run `th init ~/my-harness` for personal use or `th operator seed ~/team-seed` to prepare a new team. In an existing workspace, [preview missing files](docs/getting-started.md#fill-missing-template-files) with `th workspace fill --dry-run`.
- **Across projects.** Run `th skill install` to [choose trusted workspace Skills](docs/getting-started.md#use-a-skill-across-projects) for your user account. The links follow your local checkout.
- **Team access.** An operator [sets up one Cell service](docs/team-setup.md) and a private GitHub branch. Members sign in through Cell. Access to business code stays with each member's own GitHub account.
- **Share a change.** Run `th publish` to choose files. To [share a new file or directory](docs/getting-started.md#share-a-tested-change), name it explicitly, for example `th publish Makefile tools/checks`. Review and confirm the selection. Teammates can pick it up with `th sync`.
- **Team Secrets.** From a registered team workspace, run `th secret set ISSUES_TOKEN` and preview `th run --dry-run -- python3 tools/count.py`. A trusted program launched with [Team Secrets](docs/secrets.md) keeps its system environment and fills unset names from the selected team.
- **Local checks.** [Schedule a personal command or a Skill task](docs/schedules.md) on macOS or Linux. Review the code and choose a time for each checkout. Sync leaves execution disabled until you approve it. The [user service](docs/schedules.md#manage-the-user-service) runs approved tasks across your workspaces.
- **Agent collaboration.** Find registered local conversations with `th agent list`. Preview a request with `th agent invite gemini claude --dry-run`. Run `th agent capabilities` to [compare support in your build](docs/agents.md). Version 0.6.17 has experimental macOS routes for ChatGPT via Codex, Gemini Desktop and [Claude Desktop Code](docs/agents.md#connect-claude-desktop-code-locally). Register locally first. [Team delivery](docs/agents.md#contact-another-computer) needs separate approval on each device for each team. Verify both directions with your actual hosts. Chat and Cowork support [explicit handoffs](docs/peer-review.md). The [Zed check](docs/agents.md#check-a-zed-installation) only inspects the installation.
- **Private background jobs (experimental).** Check `th job routes` before [submitting a Codex review or a Claude Remote Control session](docs/jobs.md). Follow a Claude session in Desktop, request an interruption and correct the next turn.
- **Local Autopilot (experimental).** [Assign a task in ordinary language](docs/agents.md#coordinate-one-autopilot-task) to one or more registered agents. Check availability in your build before starting.
- **Optional workflows.** [Review code with a peer](docs/peer-review.md) or [hand off a synthetic check](docs/independent-check.md) to a separately approved Codex or Claude Code CLI. Both packages are available separately in this repository.
- **Automation.** An authorized job can run `th publish repositories.yaml --apply --json`. Use `--review` when you want to decide later. Check `th publish --help` for the options supported by your installed version.

[Walkthrough](docs/getting-started.md) · [Commands](docs/commands.md) · [Recovery](docs/troubleshooting.md) · [Build and test](CONTRIBUTING.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md)

Licensed under [Apache 2.0](LICENSE).
