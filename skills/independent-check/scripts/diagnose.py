"""Report file metadata only. Never load a profile or invoke a candidate."""
import argparse
import json
import os
from pathlib import Path
import signal
import stat


def inspect_candidates(candidates):
    reason = "NOT_FOUND"
    for path in candidates:
        try:
            mode = path.stat().st_mode
        except (FileNotFoundError, NotADirectoryError):
            continue
        if stat.S_ISREG(mode) and os.access(path, os.X_OK):
            return "IDENTITY_UNAVAILABLE"
        reason = "NOT_EXECUTABLE"
    return reason


def timed_out(signum, frame):
    raise TimeoutError


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.exit(2, "Invalid diagnostic arguments. See --help.\n")


def main():
    parser = Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--provider", choices=("codex", "claude", "agy"), required=True)
    parser.add_argument("--binary", type=Path, help="Inspect only this absolute path")
    args = parser.parse_args()
    if args.binary is not None:
        if not args.binary.is_absolute():
            parser.error("--binary requires an absolute path")
        candidates = [args.binary]
    else:
        # A relative or empty PATH entry depends on the caller's checkout.
        candidates = (Path(folder) / args.provider for folder in os.get_exec_path()
                      if os.path.isabs(folder))

    signal.signal(signal.SIGALRM, timed_out)
    signal.alarm(5)
    try:
        reason = inspect_candidates(candidates)
    except OSError:
        reason = "INSPECTION_UNAVAILABLE"
    finally:
        signal.alarm(0)
    print(json.dumps({"provider": args.provider, "status": "blocked", "reason": reason,
                      "principal_verified": False, "usage_verified": False,
                      "authorized": False, "can_run": False}))


if __name__ == "__main__":
    main()
