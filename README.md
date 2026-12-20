# Team Harness

Keep the instructions and skills your coding agent uses in a personal Git workspace. When a fix proves useful, review exactly what to share. A teammate can inspect that version, adopt it and run the same check while keeping their own work.

## Start with the th Skill

Install the [official Skill](skills/th/SKILL.md) in Codex with the [Skills CLI](https://github.com/vercel-labs/skills). The launcher can install the native client on first use with your permission. You need Git and an internet connection for the first download. Subsequent personal work runs offline.

```sh
npx skills add justaskwell/team-harness --skill th -g -a codex
```

Open a fresh agent session and ask for a concrete result.

> Set up a personal workspace at ~/my-harness. Turn my release checklist into a reusable Skill. Test it on one passing example and one missing the release notes. Keep the changes local.

For a terminal-first setup, see [install the native client](docs/getting-started.md#install-the-native-client). The macOS arm64 and Linux x86-64 packages include the same Skill. You can also [build from a checkout](docs/getting-started.md#build-from-source).

## Work together

- **Personal work.** Put everyday instructions in `AGENTS.md`, reusable workflows in `.agents/skills/` and GitHub project references in `repositories.yaml`. Use `th doctor` to find the actual sources.
- **Across projects.** Run `th skill install` to [choose trusted workspace Skills](docs/getting-started.md#use-a-skill-across-projects) for your user account. The links follow your local checkout.
- **Team access.** An operator [sets up one Cell service](docs/team-setup.md) and a private GitHub branch. Members sign in through Cell. Access to business code stays with each member's own GitHub account.
- **Review and share.** Inspect changes with `th diff`. Run `th publish` to choose files, even from the same local commit. The service records a reviewed selection as one commit. Other members choose when to adopt it with `th sync`.
- **Local checks.** [Schedule a personal command or a Skill task](docs/schedules.md) on macOS or Linux. Review the code and choose a time for each checkout. Sync leaves execution disabled until you approve it.
- **Automation.** Agents use `th schema --index --json` to discover commands and `th status --for publish --json` to check readiness. A publication requires approval of a specific preview. Use `th login` to type or paste a team URL or invitation link, then complete sign-in in the browser.

[Walkthrough](docs/getting-started.md) · [Commands](docs/commands.md) · [Recovery](docs/troubleshooting.md) · [Build and test](CONTRIBUTING.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md)

Licensed under [Apache 2.0](LICENSE).
