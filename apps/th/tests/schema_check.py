"""Compare successful fixture responses to the CLI's own offline schema."""
import json
import os
import subprocess
import sys
from functools import lru_cache

TYPES = {bool: "boolean", int: "integer", str: "string", list: "array", dict: "object"}


@lru_cache(maxsize=1)
def contracts():
    raw = subprocess.check_output([sys.argv[1], "schema", "--json"], timeout=20,
                                  env=dict(os.environ, TH_AUTO_UPDATE="0"))
    return {op["id"]: op["output_schema"]["variants"]
            for op in json.loads(raw)["data"]["operations"]}


def check(args, data):
    while args[0].startswith("--"):
        args = args[2 if args[0] == "--workspace" else 1:]
    op = args[0] if args[0] in contracts() else ".".join(args[:2])
    failures = {}
    for variant in contracts()[op]:
        fields = variant["fields"]
        missing = [k for k, f in fields.items() if f["required"] and k not in data]
        wrong = [k for k, v in data.items()
                 if k not in fields or not (fields[k]["nullable"] if v is None else
                                            fields[k]["type"] == TYPES.get(type(v)))]
        if not missing and not wrong:
            return
        failures[variant["form"]] = dict(missing=missing, wrong=wrong)
    raise AssertionError((op, failures))
