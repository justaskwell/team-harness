#!/usr/bin/env python3
'''Check application, module and PostgreSQL schema boundaries.'''

from __future__ import annotations

import argparse
import json
import re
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
    if mode not in {"isolated", "shared-transaction"}:
        raise ArchitectureError("explicit workspace.metadata.modular-monolith.data-mode is required")
    owners = config.get("data-modules")
    if not isinstance(owners, list) or any(not isinstance(owner, str) for owner in owners):
        raise ArchitectureError("data-modules must list the registered module owners")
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
    if len(owners) != len(set(owners)) or set(owners) - module_names:
        raise ArchitectureError("data-modules contains duplicate or unknown owners")
    modules = []
    for name in sorted(module_names):
        modules.append(
            {
                "name": name,
                "dependencies": dependencies[name],
                "postgres_schema": (
                    name.replace("-", "_") if name in owners else None
                ),
            }
        )
    return {
        "data_mode": mode,
        "migration_layout": "workspace" if mode == "shared-transaction" else "module",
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


def sql_fragments(path: Path, source: str, *, only_sql: bool = True) -> list[str]:
    if path.suffix == ".sql":
        return [source]
    fragments = []
    # Literal SQL only. Dynamic construction and calls into SQL functions need review
    # and database tests; this checker is not a Rust/SQL parser or a security sandbox.
    for match in re.finditer(r'\br(?P<hash>\#*)"(?P<raw>[\s\S]*?)"(?P=hash)|"(?P<normal>(?:\\.|[^"\\])*)"', source):
        if match.group("raw") is not None:
            value = match.group("raw")
        else:
            try:
                value = json.loads('"' + match.group("normal") + '"')
            except ValueError:
                value = match.group("normal")
        if not only_sql or re.match(r"\s*(?:--[^\n]*\n\s*)*(SELECT|WITH|INSERT|UPDATE|DELETE|CREATE|ALTER|DROP|TRUNCATE|MERGE|COPY|SET|RESET|BEGIN|COMMIT|ROLLBACK|CALL|DO|GRANT|REVOKE|EXPLAIN)\b", value, re.I):
            fragments.append(value)
    return fragments


def tokens(sql: str) -> list[tuple[str, str]]:
    result = []
    pattern = r"'(?:''|[^'])*'|\"(?:\"\"|[^\"])*\"|--[^\n]*|/\*[\s\S]*?\*/|[A-Za-z_][A-Za-z_0-9]*|[.;()]"
    for match in re.finditer(pattern, sql):
        value = match.group()
        if value.startswith(("'", "--", "/*")):
            continue
        kind = "identifier" if value.startswith('"') else "word"
        result.append((kind, value.strip('"').lower()))
    return result


def schema_references(sql: str, schemas: dict[str, str]) -> set[str]:
    parts = tokens(sql)
    return {value for index, (_, value) in enumerate(parts[:-1])
            if value in schemas and parts[index + 1][1] == "."}


def check_data_access(root: Path, report: dict) -> list[str]:
    errors = []
    mode = report["data_mode"]
    schemas = {m["postgres_schema"]: m["name"] for m in report["modules"] if m["postgres_schema"]}
    owners = set(schemas.values())
    root_migrations = root / "migrations"
    if mode == "isolated" and root_migrations.exists():
        errors.append("root migrations directory has no business owner in isolated mode")
    if mode == "shared-transaction" and owners and not root_migrations.is_dir():
        errors.append("shared-transaction data owners require workspace migrations")
    for module in report["modules"]:
        directory = root / "modules" / module["name"] / "migrations"
        if mode == "shared-transaction" and directory.exists():
            errors.append(f"module migrations conflict with shared-transaction mode: {directory.relative_to(root)}")
        if mode == "isolated" and bool(module["postgres_schema"]) != directory.is_dir():
            errors.append(f"migration ownership mismatch for {module['name']}")
    for area in ("apps", "crates"):
        for directory in (root / area).glob("*/migrations"):
            errors.append(f"migration directory has no module owner: {directory.relative_to(root)}")

    forbidden_writes = {"insert", "update", "delete", "merge", "create", "alter", "drop", "truncate", "copy", "into", "grant", "revoke", "call", "do", "set", "reset", "begin", "commit", "rollback"}
    roots = [root / name for name in ("modules", "apps", "crates", "migrations")]
    for base in roots:
        for path in base.rglob("*"):
            if not path.is_file() or path.suffix not in {".rs", ".sql"}:
                continue
            rel = path.relative_to(root)
            parts = rel.parts
            source = path.read_text()
            fragments = sql_fragments(path, source)
            references = set().union(*(schema_references(sql, schemas) for sql in sql_fragments(path, source, only_sql=False)))
            owner = parts[1] if parts[0] == "modules" else None
            is_query = len(parts) >= 5 and parts[0] == "apps" and parts[2:4] == ("src", "queries")
            is_migration = parts[0] == "migrations"
            if is_migration:
                match = re.search(r"^\s*--\s*owner:\s*([a-z][a-z0-9-]*)\s*$", source, re.M)
                owner = match.group(1) if match else None
                if owner not in owners:
                    errors.append(f"workspace migration must declare a registered owner: {rel}")
            if owner is not None:
                for sql in fragments:
                    for schema in re.findall(r'\b(?:CREATE|ALTER|DROP)\s+SCHEMA\s+(?:IF\s+(?:NOT\s+)?EXISTS\s+)?"?([a-z_][a-z_0-9]*)', sql, re.I):
                        if schemas.get(schema) != owner:
                            errors.append(f"schema operation does not match data owner: {rel}")
            if is_query and mode == "shared-transaction":
                for sql in fragments:
                    if any(kind == "word" and value in forbidden_writes for kind, value in tokens(sql)):
                        errors.append(f"query projection must be read-only: {rel}")
                if references:
                    match = re.search(r"^\s*(?://|--)\s*data-owners:\s*([^\n]+)$", source, re.M)
                    declared = {name.strip() for name in match.group(1).split(",")} if match else set()
                    used = {schemas[schema] for schema in references}
                    if declared != used:
                        errors.append(f"query data-owners must match referenced owners {sorted(used)}: {rel}")
                continue
            for schema in sorted(references):
                if schemas[schema] != owner:
                    errors.append(f"schema reference {schema} in {rel}; owner is not {owner or 'this application/public crate'}")
    return errors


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

    errors.extend(check_data_access(root, report))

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
