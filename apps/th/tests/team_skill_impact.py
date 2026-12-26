"""Preview the exact published package, then check it in an independent Viewer checkout."""
import json
from pathlib import Path
import subprocess
import sys
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import schema_check
from team_agent import CLI, device


PACKAGE = Path(".agents/skills/inventory")
GUIDE = PACKAGE / "SKILL.md"
CHECK = PACKAGE / "scripts/check.py"
NOTES = PACKAGE / "references/notes.md"
ADDED = PACKAGE / "scripts/new.py"
SHARED = Path("scripts/shared.py")
RECIPE = PACKAGE / "schedules.yaml"
TASK = "inventory/scan"


def git(client, *args):
    return subprocess.check_output(
        ["git", *args], env=client.env, cwd=client.project, timeout=10,
        stdin=subprocess.DEVNULL, text=True,
    ).strip()


def impact(preview, change):
    row, = preview["skill_impact"]
    assert row["name"] == "inventory" and row["change"] == change
    return row


def references(readiness):
    return {r["path"]: (r["scope"], r["status"]) for r in readiness["references"]}


with device("alex", "editor") as editor, device("blair", "viewer") as viewer:
    for client in (editor, viewer):
        client.cli("init", client.project, "--team", "demo")
        # Even an unexpected activation must stay inside the disposable manager.
        (client.home / "fail-start").touch()

    root = editor.project
    guide = """---
name: inventory
description: Check local inventory.
metadata:
  th-tools: python3
---
[Check](scripts/check.py) [Notes](references/notes.md) [Shared](../../../scripts/shared.py)
"""
    recipe = """version: 1
schedules:
  - name: scan
    description: Check inventory
    cron: "15 4 * * *"
    run: ["python3", "scripts/check.py"]
"""
    check = '#!/usr/bin/env python3\nfrom pathlib import Path\n(Path.home() / "unexpected-run").touch()\n'
    for path, body in [(GUIDE, guide), (RECIPE, recipe), (CHECK, check),
                       (NOTES, "Published notes"), (SHARED, check)]:
        (root / path).parent.mkdir(parents=True, exist_ok=True)
        (root / path).write_text(body)
    (root / CHECK).chmod(0o755)

    baseline = editor.cli("publish", PACKAGE, SHARED, "--review")
    initial = impact(baseline, "added")
    assert initial["executable"] == [str(CHECK)]
    assert initial["readiness"]["check"] == dict(status="available", path="scripts/check.py", executed=False)
    assert initial["schedules"]["added"] == [TASK] and not initial["schedules"]["review"]
    assert references(initial["readiness"])[str(SHARED)] == ("workspace", "present")
    editor.cli("publish", "--confirm", baseline["review_id"])
    viewer.cli("sync")
    assert not viewer.cli("schedule", "status", TASK)["enabled"]
    grant = viewer.cli("schedule", "enable", TASK, "--apply")
    assert grant["enabled"] and not grant["daemon_ready"]

    # Compare against the adopted tree, even when only a dependency is selected.
    private = "unselected-" + uuid.uuid4().hex
    (root / SHARED).write_text("# " + private)
    dependency = impact(editor.cli("publish", SHARED, "--dry-run"), "dependency")
    assert str(SHARED) in dependency["selected"]
    assert not dependency["schedules"]["review"]
    (root / RECIPE).write_text(recipe.replace("name: scan", "name: digest"))
    changed = impact(editor.cli("publish", RECIPE, "--dry-run"), "modified")
    assert changed["schedules"]["removed"] == [TASK]
    assert changed["schedules"]["added"] == ["inventory/digest"]
    (root / RECIPE).write_text(recipe)
    # Deleting the complete package retires the old recipe. Deleting just
    # its executable leaves a blocked entry, even with the guide unselected.
    (root / PACKAGE).rename(editor.home / "held")
    removed = impact(editor.cli("publish", PACKAGE, "--dry-run"), "deleted")
    assert removed["readiness"] is None and removed["schedules"]["removed"] == [TASK]
    (editor.home / "held").rename(root / PACKAGE)
    (root / CHECK).unlink()
    missing = impact(editor.cli("publish", CHECK, "--dry-run"), "modified")
    assert missing["deleted"] == missing["schedules"]["missing_entries"] == [str(CHECK)]
    assert references(missing["readiness"])[str(CHECK)] == ("package", "missing")
    assert missing["readiness"]["status"] == "blocked"
    assert missing["readiness"]["check"]["status"] == "not_found"
    (root / CHECK).write_text(check)
    (root / CHECK).chmod(0o755)

    # No working file or team blob exists for this staged-only custom path.
    custom = Path("tools/extra.py")
    (root / custom.parent).mkdir(exist_ok=True)
    (root / custom).write_text(private)
    git(editor, "add", "--", custom)
    (root / custom).unlink()
    (root / GUIDE).write_text(guide + "[Helper](../../../tools/extra.py)\n")
    preview = editor.cli("publish", GUIDE, "--dry-run")
    report = impact(preview, "modified")
    assert str(custom) in report["retained"] and str(custom) in report["unpublished"]
    assert references(report["readiness"])[str(custom)] == ("workspace", "missing")
    assert private not in json.dumps(preview)
    git(editor, "restore", "--staged", "--", custom)

    # A new reference exists locally. Selecting only the staged guide omits it.
    (root / NOTES).write_text(private)
    (root / ADDED).write_text("# selected helper\n")
    staged = guide + "[New](scripts/new.py)\n"
    (root / GUIDE).write_text(staged)
    git(editor, "add", "--", GUIDE, ADDED)
    (root / GUIDE).write_text(guide + private)
    (root / ADDED).write_text("# " + private)
    preview = editor.cli("publish", GUIDE, "--staged", "--dry-run")
    partial = impact(preview, "modified")
    assert references(partial["readiness"])[str(ADDED)] == ("package", "missing")
    assert partial["readiness"]["status"] == "blocked"
    assert {str(ADDED), str(NOTES), str(SHARED)} <= set(partial["retained"])
    assert references(partial["readiness"])[str(NOTES)] == ("package", "present")
    human = subprocess.run(
        [CLI, "publish", GUIDE, "--staged", "--dry-run", "--non-interactive"],
        env=editor.env, cwd=root, stdin=subprocess.DEVNULL, text=True, timeout=18,
        capture_output=True, check=True,
    )
    assert private not in human.stdout + human.stderr
    explanation = human.stdout.split("diff --git", 1)[0]
    assert "Skill impact" in explanation and TASK in explanation
    assert "review" in explanation.lower() and "missing" in explanation.lower()
    assert str(ADDED) in explanation and str(NOTES) in explanation
    working = impact(editor.cli("publish", GUIDE, "--worktree", "--dry-run"), "modified")
    assert str(ADDED) not in references(working["readiness"])
    assert partial["unpublished"] == [str(ADDED)]
    assert f"Omitted (missing from team)  {ADDED}" in explanation
    assert f"Omitted (keeps team version)  {NOTES}" in explanation

    selected = [str(GUIDE), str(ADDED)]
    complete = editor.cli("publish", *selected, "--staged", "--dry-run")
    saved = editor.cli("publish", *selected, "--staged", "--review")
    schema_check.check(["publish"], complete)
    schema_check.check(["publish"], saved)
    assert complete["skill_impact"] == saved["skill_impact"]
    assert complete["expected_tree"] == saved["expected_tree"]
    row = impact(saved, "modified")
    assert sorted(row["selected"]) == sorted(selected) == sorted(saved["paths"])
    assert row["schedules"]["review"] == [TASK]
    assert row["readiness"]["status"] == "unverified"
    assert row["readiness"]["tools"] == [{"name": "python3", "status": "unverified"}]
    assert references(row["readiness"])[str(ADDED)] == ("package", "present")
    assert private not in json.dumps([preview, complete, saved])
    (root / GUIDE).write_text(staged + private)
    frozen = editor.cli("status", "--preview", saved["review_id"])
    schema_check.check(["status"], frozen)
    assert frozen == saved
    assert private not in json.dumps(frozen)
    receipt = editor.cli("publish", "--confirm", saved["review_id"])
    assert receipt["status"] == "confirmed" and receipt["tree"] == saved["expected_tree"]
    assert (root / GUIDE).read_text() == staged + private

    viewer.cli("sync", "--fetch-only")
    assert viewer.cli("schedule", "status", TASK)["approval"] == "current"
    adopted = viewer.cli("sync", "--to", receipt["commit"])
    paused, = adopted["schedules"]
    assert paused["task"] == TASK and paused["status"] == "paused"
    assert sorted(paused["changed_files"]) == sorted(selected)
    status = viewer.cli("schedule", "status", TASK)
    assert status["saved_revision"] == grant["saved_revision"]
    assert status["approval"] == "stale" and status["dispatch"] == "blocked"
    assert status["last_run"] is None
    assert any(b["code"] == "SCHEDULE_REVIEW_REQUIRED" for b in status["blockers"])
    actual, = viewer.cli("doctor", "--skill", "inventory")["skills"]
    assert references(actual["readiness"]) == references(row["readiness"])
    assert actual["readiness"]["check"]["executed"] is False
    assert actual["readiness"]["tools"] == [{"name": "python3", "status": "present"}]
    assert (viewer.project / GUIDE).read_text() == staged
    assert (viewer.project / ADDED).read_text() == "# selected helper\n"
    assert (viewer.project / NOTES).read_text() == "Published notes"
    assert (viewer.project / SHARED).read_text() == check
    assert private not in git(viewer, "show", "--format=full", "HEAD")
    paths = git(viewer, "diff-tree", "--no-commit-id", "-r", "--name-only", "HEAD")
    assert paths.splitlines() == sorted(selected)
    for client in (editor, viewer):
        assert not (client.home / "unexpected-run").exists()
        assert not (client.home / ".th/daemon/control.sock").exists()
