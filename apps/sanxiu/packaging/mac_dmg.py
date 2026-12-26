#!/usr/bin/env python3
"""Create a read-only, drag-to-Applications DMG from a native Sanxiu candidate."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
from candidate import digest, require, run
from mac_bundle import EXEC, package

HDIUTIL = "/usr/bin/hdiutil"
DISKUTIL = "/usr/sbin/diskutil"


def create_image(contents, name, image):
    # Probe the subcommand itself and confirm --volumeName is supported before using diskutil.
    try:
        help_text = run(
            DISKUTIL, "image", "create", "from", "--help", stderr=subprocess.STDOUT
        )
    except subprocess.CalledProcessError:
        help_text = ""
    if "--volumeName" in (help_text or ""):
        run(
            DISKUTIL,
            "image",
            "create",
            "from",
            "--volumeName",
            name,
            "--format",
            "UDZO",
            contents,
            image,
        )
    else:
        run(
            HDIUTIL,
            "create",
            "-volname",
            name,
            "-srcfolder",
            contents,
            "-fs",
            "HFS+",
            "-format",
            "UDZO",
            image,
        )


def create_dmg(candidate, output, app_bundle=None):
    output = output.absolute()
    require(output.suffix == ".dmg", "Choose a .dmg file")
    require(not os.path.lexists(output), "Output already exists")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".sanxiu-dmg-", dir=output.parent) as tmp:
        work = Path(tmp)
        contents = work / "contents"
        if app_bundle is not None:
            app_bundle = app_bundle.absolute()
            require(
                app_bundle.is_dir() and app_bundle.suffix == ".app",
                "Choose a .app bundle",
            )
            binary = app_bundle / EXEC
            require(binary.is_file(), "App bundle is missing executable")
            meta = json.loads((candidate.absolute() / "release.json").read_text())
            contents.mkdir(parents=True, exist_ok=True)
            staged_app = contents / app_bundle.name
            shutil.copytree(app_bundle, staged_app, symlinks=True)
            bundle = {
                "app": str(staged_app),
                "target": meta["target"],
                "commit": meta["commit"],
                "signed_sanxiu_sha256": digest(binary),
            }
        else:
            bundle = package(candidate, contents)
        name = Path(bundle["app"]).stem
        (contents / "Applications").symlink_to("/Applications")
        image = work / "Sanxiu.dmg"
        create_image(contents, name, image)
        run(HDIUTIL, "verify", image)
        checksum = digest(image)
        # Publish only a verified image and never replace a concurrent output.
        os.link(image, output)
    return {
        "dmg": str(output),
        "sha256": checksum,
        "target": bundle["target"],
        "commit": bundle["commit"],
        "signed_sanxiu_sha256": bundle["signed_sanxiu_sha256"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument(
        "--app-bundle",
        type=Path,
        help="Reuse an existing .app bundle instead of re-bundling",
    )
    args = parser.parse_args()
    print(json.dumps(create_dmg(args.candidate, args.output, args.app_bundle), indent=2))


if __name__ == "__main__":
    try:
        main()
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Mac disk image failed · {error}")
