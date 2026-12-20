#!/usr/bin/env python3
'''Check application, business module and shared crate boundaries.'''

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
FORBIDDEN_PUBLIC_NAMES = {
    "base",
    "common",
    "core",
    "shared",
    "shared-models",
    "utils",
}


class ArchitectureError(RuntimeError):
    pass


def cargo_metadata(root: Path) -> dict:
    completed = subprocess.run(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        cwd=root,
        capture_output=True,
        check=False,
        text=True,
    )
    if completed.returncode != 0:
        raise ArchitectureError(
            completed.stderr.strip() or "cargo metadata failed"
        )
    return json.loads(completed.stdout)


def package_kind(root: Path, package: dict):
    try:
        relative = Path(package["manifest_path"]).resolve().relative_to(
            root.resolve()
        )
    except (KeyError, ValueError):
        return None
    parts = relative.parts
    if len(parts) == 3 and parts[2] == "Cargo.toml":
        if parts[0] in {"apps", "modules", "crates"}:
            return parts[0], parts[1]
    return None


def dependency_names(package: dict) -> set[str]:
    return {
        dependency["name"]
        for dependency in package.get("dependencies", [])
        if "name" in dependency
    }


def topological_order(
    module_names: set[str], dependencies: dict[str, list[str]]
) -> list[str]:
    outgoing = {name: [] for name in module_names}
    indegree = {name: 0 for name in module_names}
    for caller, providers in dependencies.items():
        for provider in providers:
            outgoing[provider].append(caller)
            indegree[caller] += 1
    ready = sorted(
        name for name, degree in indegree.items() if degree == 0
    )
    result = []
    while ready:
        name = ready.pop(0)
        result.append(name)
        for caller in sorted(outgoing[name]):
            indegree[caller] -= 1
            if indegree[caller] == 0:
                ready.append(caller)
                ready.sort()
    return result


def build_report(root: Path, metadata: dict) -> dict:
    workspace_metadata = metadata.get("metadata") or {}
    config = workspace_metadata.get("modular-monolith") or {}
    if not isinstance(config, dict):
        raise ArchitectureError("workspace.metadata.modular-monolith must be a table")
    mode = config.get("data-mode")
    if mode != "isolated" or config.get("data-modules") != []:
        raise ArchitectureError("Team Harness requires isolated modules without a database")
    classified = {
        package["name"]: (package, package_kind(root, package))
        for package in metadata.get("packages", [])
    }
    module_names = {
        name
        for name, (_, kind) in classified.items()
        if kind is not None and kind[0] == "modules"
    }
    dependencies = {
        name: sorted(dependency_names(package) & module_names)
        for name, (package, kind) in classified.items()
        if kind is not None and kind[0] == "modules"
    }
    modules = [
        {"name": name, "dependencies": dependencies[name]}
        for name in sorted(module_names)
    ]
    return {
        "data_mode": mode,
        "crates": [
            {"name": name, "dependencies": sorted(dependency_names(package))}
            for name, (package, kind) in sorted(classified.items())
            if kind is not None and kind[0] == "crates"
        ],
        "applications": [
            {
                "name": name,
                "dependencies": sorted(dependency_names(package) & classified.keys()),
            }
            for name, (package, kind) in sorted(classified.items())
            if kind is not None and kind[0] == "apps"
        ],
        "modules": modules,
        "sync_composition_order": topological_order(
            module_names, dependencies
        ),
    }


def check_architecture(root: Path, metadata: dict, report: dict) -> dict:
    errors = []
    warnings = []
    classified = {
        package["name"]: (package, package_kind(root, package))
        for package in metadata.get("packages", [])
    }
    kinds = {
        name: kind[0]
        for name, (_, kind) in classified.items()
        if kind is not None
    }
    module_names = {
        name for name, kind in kinds.items() if kind == "modules"
    }
    apps = {name for name, kind in kinds.items() if kind == "apps"}
    for name, output in (("th", "bin"), ("th-server", "cdylib")):
        if name not in apps or not any(
            output in target["kind"] for target in classified[name][0]["targets"]
        ):
            errors.append(f"apps/{name} must provide a {output} target")

    for name, (package, kind) in classified.items():
        if kind is None:
            errors.append(f"unexpected workspace member location for {name}")
            continue
        if package.get("publish") != []:
            errors.append(f"workspace crate {name} must set publish = false")
        folder_name = kind[1]
        if folder_name != name:
            errors.append(
                f"workspace crate {name} must match directory {folder_name}"
            )

        targets = dependency_names(package)
        for target in sorted(targets & apps):
            errors.append(f"workspace crate {name} depends on app {target}")
        if kind[0] == "crates":
            for target in sorted(targets & {"cell-sdk", "reqwest"}):
                errors.append(f"public crate {name} depends on transport {target}")
            if name in FORBIDDEN_PUBLIC_NAMES:
                errors.append(
                    f"ambiguous public crate name is forbidden: {name}"
                )
            for target in sorted(targets & module_names):
                errors.append(
                    f"public crate {name} depends on business module {target}"
                )
            consumers = sum(
                name in dependency_names(other_package)
                for other_name, (other_package, other_kind) in classified.items()
                if other_name != name and other_kind is not None
            )
            if consumers < 2:
                errors.append(
                    f"public crate {name} requires at least two workspace consumers"
                )

    order = report["sync_composition_order"]
    if len(order) != len(module_names):
        errors.append("business module dependency cycle detected")

    graph = {name: sorted(dependency_names(package) & classified.keys())
             for name, (package, _) in classified.items()}
    if len(topological_order(set(graph), graph)) != len(graph):
        errors.append("workspace dependency cycle detected")

    return {
        "ok": not errors,
        "errors": sorted(set(errors)),
        "warnings": sorted(set(warnings)),
    }


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--write-report", type=Path)
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    try:
        metadata = cargo_metadata(ROOT)
        report = build_report(ROOT, metadata)
        verdict = check_architecture(ROOT, metadata, report)
        if verdict["ok"] and args.write_report is not None:
            destination = ROOT / args.write_report
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_text(
                json.dumps(report, indent=2, ensure_ascii=False) + "\n"
            )
    except (ArchitectureError, OSError, ValueError) as error:
        verdict = {
            "ok": False,
            "errors": [str(error)],
            "warnings": [],
        }
    print(json.dumps(verdict, indent=2, ensure_ascii=False))
    return 0 if verdict["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
