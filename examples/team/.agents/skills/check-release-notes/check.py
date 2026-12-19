"""Check the required headings in a release note."""
import argparse
from pathlib import Path


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("note", type=Path)
lines = parser.parse_args().note.read_text(encoding="utf-8").splitlines()
missing = [title for title in ("## Summary", "## Upgrade") if title not in lines]
if missing:
    raise SystemExit("Missing headings: " + ", ".join(missing))
print("Both release headings are present.")
