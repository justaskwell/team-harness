# Workspace

Start a coding agent here. Ask it to check the example release notes using the workspace Skill. Run the check directly with Python 3 from the root.

```sh
python3 .agents/skills/check-release-notes/check.py .agents/skills/check-release-notes/example.md
```

Keep project notes in `docs/<project>/` and private drafts in `.local/`. Run `th repo add owner/name` to add a project to [repositories.yaml](repositories.yaml).

Use `th status` and `th diff` to review changes. Commit them locally with Git. In a connected workspace, use `th publish docs/gateway` to share one project's documents and `th sync` to receive updates. Check the selection before publishing.

Preview missing defaults with `th workspace fill --dry-run` and add them with `th workspace fill`.
