"""Build a reproducible offline install kit from an explicit list of files."""

import hashlib
import json
import tempfile
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

BASE = Path(__file__).resolve().parent
EXTENSION_FILES = (
    "manifest.json",
    "inject.js",
    "worker.js",
    "popup.js",
    "popup.html",
    "popup.css",
    "recent.html",
    "LICENSE.Readability.txt",
    "LICENSE.Apache-2.0.txt",
)


def package():
    version = json.loads((BASE / "package.json").read_bytes())["version"]
    root = f"sanxiu-capture-{version}"
    destination = BASE / "build" / (root + ".zip")
    files = ["README.md", "public-keys.json", "host/install.py", "host/bridge.py"]
    for profile in ("dev", "daily"):
        files.extend(f"build/{profile}/{file}" for file in EXTENSION_FILES)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        staging = Path(temp) / "kit.zip"
        with ZipFile(staging, "w") as archive:
            for name in files:
                path = BASE / name
                if path.is_symlink() or not path.resolve().is_relative_to(BASE):
                    raise ValueError("Unexpected package member")
                entry = ZipInfo(f"{root}/{name}")
                entry.external_attr = 0o100644 << 16
                archive.writestr(entry, path.read_bytes(), compress_type=ZIP_DEFLATED)
        staging.replace(destination)
    return destination


if __name__ == "__main__":
    kit = package()
    print(hashlib.sha256(kit.read_bytes()).hexdigest(), kit)
