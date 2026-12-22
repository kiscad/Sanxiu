#!/usr/bin/env python3
"""Make a local Finder app from a trusted native build. Never replace an app or CLI."""

import argparse
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
from candidate import digest, require, run, verify
from mac_check import native_target

EXEC = Path("Contents/MacOS/writer")
ICON = Path("Contents/Resources/Sanxiu.icns")


def create_icon(source, dest, work):
    icons = work / "Sanxiu.iconset"
    icons.mkdir()
    for points in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            suffix = "@2x" if scale == 2 else ""
            pixels = str(points * scale)
            name = f"icon_{points}x{points}{suffix}.png"
            run("/usr/bin/sips", "-z", pixels, pixels, source, "--out", icons / name)
    run("/usr/bin/iconutil", "-c", "icns", "-o", dest, icons)
    require(dest.stat().st_size > 0, "Empty icon")


def identity(meta):
    dev = meta["profile"] == "dev"
    name = "Sanxiu Dev" if dev else "Sanxiu"
    version = re.match(r"\d+\.\d+\.\d+", meta["version"])[0]
    return {
        "CFBundleIdentifier": "io.github.kiscad.Sanxiu" + (".Dev" if dev else ""),
        "CFBundlePackageType": "APPL",
        "CFBundleExecutable": EXEC.name,
        "CFBundleName": name,
        "CFBundleDisplayName": name,
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleIconFile": ICON.name,
        "CFBundleShortVersionString": version,
        "CFBundleVersion": version,
        "NSHighResolutionCapable": True,
        "SanxiuBuild": meta["build"],
        "SanxiuSource": meta["source"],
    }


def sign_and_probe(app, meta, work):
    run("/usr/bin/plutil", "-lint", app / "Contents/Info.plist")
    run("/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none", app)
    run("/usr/bin/codesign", "--verify", "--strict", app)
    home = work / "scratch"
    home.mkdir()
    env = {"HOME": str(home), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin"}
    version = run(app / EXEC, "--version", cwd=home, env=env)
    require(version == meta["version_text"], "Bundle does not match the candidate")
    return run(app / EXEC, "doctor", cwd=home, env=env)


def package(source, directory, link_cli=False):
    target = native_target()
    # Apple tools run from the repository root. Resolve the caller's input first.
    source = source.absolute()
    meta = verify(source)
    require(meta["target"] == target, "Wrong Mac architecture")
    info = identity(meta)
    app = directory.absolute() / (info["CFBundleName"] + ".app")
    require(not os.path.lexists(app), "An app already exists here")
    command = "writer-dev" if meta["profile"] == "dev" else "writer"
    link = Path.home() / ".local/bin" / command if link_cli else None
    if link:
        require(not os.path.lexists(link), "Existing CLI or link")
    app.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".sanxiu-", dir=app.parent) as tmp:
        work = Path(tmp)
        staged = work / app.name
        binary = staged / EXEC
        binary.parent.mkdir(parents=True)
        (staged / ICON).parent.mkdir()
        shutil.copyfile(source / "writer", binary)
        binary.chmod(0o755)
        require(digest(binary) == meta["writer_sha256"], "Changed candidate")
        (staged / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
        create_icon(source / "sanxiu.png", staged / ICON, work)
        doctor = sign_and_probe(staged, meta, work)
        signed_hash = digest(binary)
        if link:
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(app / EXEC)
        try:
            require(not os.path.lexists(app), "Destination changed during packaging")
            staged.rename(app)
        except BaseException:
            if link and link.is_symlink() and link.readlink() == app / EXEC:
                link.unlink()
            raise
    return {
        "app": str(app),
        "cli": str(link) if link else None,
        "target": target,
        "commit": meta["commit"],
        "writer_sha256": meta["writer_sha256"],
        "signed_writer_sha256": signed_hash,
        "doctor": doctor,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("directory", type=Path, help="Parent folder for Sanxiu.app")
    parser.add_argument("--link-cli", action="store_true")
    args = parser.parse_args()
    report = package(args.candidate, args.directory, args.link_cli)
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Mac packaging failed · {error}")
