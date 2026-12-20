"""Run a native or Cell release build without embedding local directory names."""
import os
from pathlib import Path
import sys


def main(command):
    home = Path.home()
    paths = [
        (home, "/builder"),
        (Path(os.environ.get("CARGO_HOME", home / ".cargo")), "/cargo"),
        (Path(os.environ.get("RUSTUP_HOME", home / ".rustup")), "/rustup"),
        (Path(__file__).resolve().parents[1], "/src"),
    ]
    # Cargo's encoded form also handles spaces in paths. rustc uses the last match.
    sep = "\x1f"
    flags = os.environ.get("CARGO_ENCODED_RUSTFLAGS", sep.join(os.environ.get("RUSTFLAGS", "").split()))
    remaps = [f"--remap-path-prefix={path.resolve()}={target}" for path, target in paths]
    os.environ["CARGO_ENCODED_RUSTFLAGS"] = sep.join(filter(None, [flags, *remaps]))
    os.execvp(command[0], command)


if __name__ == "__main__":
    main(sys.argv[1:])
