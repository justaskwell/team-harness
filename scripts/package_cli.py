"""Create a native release archive and a standalone Skill from the same checkout."""
import argparse
import gzip
import hashlib
import io
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tarfile


ROOT = Path(__file__).resolve().parents[1]
SKILL = ROOT / "skills/th"
TARGETS = {("Darwin", "arm64"): "aarch64-apple-darwin",
           ("Linux", "x86_64"): "x86_64-unknown-linux-gnu"}


def package(binary, destination):
    target = TARGETS[(platform.system(), platform.machine())]
    binary = binary.resolve()
    version = subprocess.check_output([binary, "--version"], text=True,
                                      env=dict(os.environ, TH_AUTO_UPDATE="0")).strip()
    match = re.fullmatch(r"th (\d+\.\d+\.\d+)", version)
    if not match:
        raise ValueError("unexpected executable version")
    version = match[1]
    destination.mkdir(exist_ok=True, parents=True)
    version_file = destination / "VERSION"
    if version_file.exists() and version_file.read_text().strip() != version:
        raise ValueError("use a separate output directory for this version")
    version_file.write_text(version + "\n")
    archive = destination / f"th-v{version}-{target}.tar.gz"
    files = {"th": (binary, 0o755), "VERSION": (version_file, 0o644),
             "skills/th/SKILL.md": (SKILL / "SKILL.md", 0o644)}
    with gzip.GzipFile(archive, "wb", mtime=0) as stream, tarfile.open(mode="w", fileobj=stream) as tar:
        for name, (path, mode) in files.items():
            info = tarfile.TarInfo(name)
            info.mode = mode
            data = path.read_bytes()
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    shutil.copytree(SKILL, destination / "skills/th", dirs_exist_ok=True)
    shutil.copy2(SKILL / "scripts/install.sh", destination / "install.sh")
    with (destination / "SHA256SUMS").open("w") as output:
        assets = [version_file, destination / "install.sh", *destination.glob(f"th-v{version}-*.tar.gz")]
        for path in sorted(assets):
            output.write(hashlib.sha256(path.read_bytes()).hexdigest() + "  " + path.name + "\n")
    return archive


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/th")
    parser.add_argument("--output", type=Path, default=ROOT / "target/distribution")
    args = parser.parse_args()
    print(package(args.binary, args.output))
