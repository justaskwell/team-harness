---
name: check-release-notes
description: Review a Markdown release note for a summary, an upgrade section and actionable guidance for readers.
metadata:
  th-tools: python3
  th-files: check.py
---

# Check release notes

Read the note in the context of the release. Use the directory containing this guide as `SKILL_DIR`. From the project's directory, run `python3 "$SKILL_DIR/check.py" <file>` with the path to the note. Try [the example](example.md) to verify the check. The script checks two headings. Use the release changes to assess accuracy and identify any missing upgrade instructions.
