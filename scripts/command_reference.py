"""Render the public reference using the built CLI's offline schema."""
import argparse
import json
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
DOC = ROOT / "docs/commands.md"
COMMON = {"workspace", "json", "non-interactive", "help"}


def render(cli):
    raw = subprocess.check_output([cli, "schema", "--json"], text=True,
                                  env=dict(os.environ, TH_AUTO_UPDATE="0"), timeout=10)
    data = json.loads(raw)["data"]
    lines = [
        "# Command reference",
        "",
        f"Generated from this checkout's `th {data['cli_version']}` build with `scripts/command_reference.py`. Installed releases may differ.",
        "Use `th --help` for groups, `th <command> --help` for syntax and `th schema <command> --json` for arguments, defaults and conflicts.",
        "",
        "Use `--workspace <directory>` to select an initialized root except for `init`, `workspace forget`, `operator`, `daemon`, `agent`, `job routes` and user-wide readiness checks. Use `--non-interactive` to disable prompts or `--json` to also request a single machine-readable result. Neither option grants permission.",
        "",
        "For a paged result, pass the returned cursor to `--cursor` with the same query. Restart the inspection if its input changes.",
        "",
        "## Exit codes",
        "",
        *[f"- `{n}` means {label.replace('_', ' ')}." for n, label in enumerate(data["exit_codes"])],
        "",
        "Inspect the returned data even on success. A request lookup can describe a pending write.",
        "",
        "For [Team Secrets](secrets.md), use `th run -- <program> [args...]`. A launched program supplies its own exit status. Putting `--json` before the separator suppresses child output. Options after it belong to the program.",
        "",
        "Read `output_schema.variants` in the full schema for successful `data` shapes. Each form lists fields with their type, requiredness and nullability. Use `group` in the index to identify the audience.",
        "",
        "Use `th status --for <operation> --json` for independent blockers and one suggested next action. A known blocker gives false, insufficient evidence alone gives null, and verified prerequisites give true. The operation still checks the actual inputs and authority.",
        "",
        "## Member operations",
    ]
    for op in data["operations"]:
        if op["id"] == "operator.seed":
            lines.extend(["", "## Operator operations"])
        name = op["id"].replace(".", " ")
        lines.extend(["", f"### th {name}", "", op["summary"] + "."])
        args = [arg for arg in op["arguments"] if arg["id"] not in COMMON]
        if args:
            lines.append("")
        for arg in args:
            flag = "--" + arg["flag"] if arg["flag"] else "<" + arg["id"] + ">"
            if arg["short"]:
                flag += ", -" + arg["short"]
            values = ", ".join(f"`{value}`" for value in arg["allowed"])
            note = f" ({values})" if values else ""
            lines.append(f"- `{flag}` — {arg['description']}{note}")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    content = render(ROOT / "target/release/th")
    if args.check:
        if not DOC.exists() or DOC.read_text() != content:
            raise SystemExit("Rebuild th and run python3 scripts/command_reference.py")
    else:
        DOC.write_text(content)
