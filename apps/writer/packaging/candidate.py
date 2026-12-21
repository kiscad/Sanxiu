#!/usr/bin/env python3
"""Build a native Sanxiu candidate from a clean, pinned Git archive.

Checksums detect damage only. Only install artifacts from a trusted build.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SOURCES = ("Cargo.toml", "Cargo.lock", "apps", "crates", "vendor", "xtask", "tests")
ICONS = ("sanxiu.svg", "sanxiu-128.png", "sanxiu-512.png", "sanxiu.png")
LAUNCHERS = ("io.github.kiscad.Sanxiu.desktop", "io.github.kiscad.Sanxiu.Dev.desktop")
PAYLOAD = ("writer", "source.tar", "source.SHA256SUMS", *ICONS, *LAUNCHERS)
REQUIRED = (
    "Cargo.toml",
    "Cargo.lock",
    "apps/writer/Cargo.toml",
    "apps/writer/build.rs",
    "apps/writer/src/main.rs",
    "apps/writer/src/build_info.rs",
    "apps/writer/src/sync/protocol/transfer.rs",
    "crates/writer-ui/src/editor_element/SanxiuTracking.ttf",
    "vendor/dotlottie-rs/deps/thorvg/inc/thorvg.h",
    *("apps/writer/assets/" + icon for icon in ICONS),
    *("apps/writer/packaging/" + name for name in LAUNCHERS),
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(*args, cwd=None, **opts):
    return subprocess.check_output(args, cwd=cwd or ROOT, text=True, **opts).strip()


def digest(path):
    hash_ = hashlib.sha256()
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1024 * 1024), b""):
            hash_.update(block)
    return hash_.hexdigest()


def sums(files):
    return "".join(f"{sha}  {name}\n" for name, sha in sorted(files.items()))


def clean_commit():
    dirty = run(
        "git",
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignore-submodules=none",
    )
    require(
        not dirty, "Commit or set aside changes and untracked files before building"
    )
    return run("git", "rev-parse", "--verify", "HEAD")


def unpack(commit, archive, source):
    subprocess.run(
        ["git", "archive", "--format=tar", "-o", archive, commit, "--", *SOURCES],
        cwd=ROOT,
        check=True,
    )
    paths = run("git", "ls-tree", "-rz", "--name-only", commit, "--", *SOURCES)
    expected = set(paths.rstrip("\0").split("\0"))
    inventory = {}
    with tarfile.open(archive) as tar:
        for member in tar:
            if member.isdir():
                continue
            name = member.name
            path = Path(name)
            require(
                member.isfile()
                and not path.is_absolute()
                and ".." not in path.parts
                and name in expected
                and "\n" not in name,
                "Unexpected archive entry",
            )
            target = source / path
            target.parent.mkdir(parents=True, exist_ok=True)
            with tar.extractfile(member) as data, target.open("xb") as out:
                shutil.copyfileobj(data, out)
            target.chmod(member.mode & 0o755)
            inventory[name] = digest(target)
    require(expected == set(inventory), "Incomplete source archive")
    for name in REQUIRED:
        require(
            name in inventory and (source / name).stat().st_size,
            f"Missing resource or module: {name}",
        )
    return inventory


def parse_version(text):
    lines = text.splitlines()
    require(len(lines) == 4, "Incomplete build information")
    info = lines[0].split(" · ")
    require(
        len(info) == 4
        and re.fullmatch(r"Sanxiu [0-9]+\.[0-9]+\.[0-9]+[\w.+-]*", info[0])
        and info[1] in ("daily", "dev")
        and re.fullmatch(r"[a-zA-Z0-9_.-]+", info[2])
        and info[3] == "release",
        "Invalid version, profile, target or mode",
    )
    require(re.fullmatch(r"source [0-9a-f]{64}", lines[1]), "Missing source ID")
    require(
        re.fullmatch(r"build [0-9a-f]{20} · rustc .+", lines[2]),
        "Missing build ID or compiler",
    )
    require(
        re.fullmatch(
            r"schema \d+\.\.=\d+ \(write \d+\) · repository \d+\.\.=\d+", lines[3]
        ),
        "Missing format compatibility",
    )
    return {
        "version": info[0].split()[1],
        "profile": info[1],
        "target": info[2],
        "source": lines[1].split()[1],
        "build": lines[2].split()[1],
        "compiler": lines[2].split(" · ", 1)[1],
        "formats": lines[3],
    }


def verify(directory):
    """Validate without executing the binary, including on a different OS."""
    names = (*PAYLOAD, "release.json")
    for name in (*names, "SHA256SUMS"):
        file = directory / name
        require(
            file.is_file() and not file.is_symlink() and file.stat().st_size > 0,
            f"Missing {name}",
        )
    actual = {name: digest(directory / name) for name in names}
    require(
        sums(actual) == (directory / "SHA256SUMS").read_text(),
        "Candidate checksum mismatch",
    )
    report = json.loads((directory / "release.json").read_text())
    version = parse_version(report["version_text"])
    require(
        all(report.get(k) == v for k, v in version.items()),
        "Inconsistent version information",
    )
    require(
        re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", report["commit"]), "Missing commit"
    )
    require(actual["writer"] == report["writer_sha256"], "Binary checksum mismatch")
    require(
        actual["source.tar"] == report["archive_sha256"], "Source checksum mismatch"
    )
    return report


def compare(directories):
    reports = [verify(path) for path in directories]
    for key in ("commit", "source", "version", "formats", "profile"):
        require(len({r[key] for r in reports}) == 1, f"Candidates differ in {key}")
    return reports


def build(output, profile, offline, jobs):
    commit = clean_commit()
    require(not os.path.lexists(output), "Choose a new output directory")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".candidate-", dir=output.parent) as temp:
        work = Path(temp)
        dist = work / "dist"
        dist.mkdir()
        source = work / "src"
        inventory = unpack(commit, dist / "source.tar", source)
        (dist / "source.SHA256SUMS").write_text(sums(inventory))
        cmd = [
            "cargo",
            "build",
            "--locked",
            "--release",
            "-p",
            "writer",
            "--bin",
            "writer",
            "--message-format=json-render-diagnostics",
        ]
        if profile == "daily":
            cmd.extend(["--features", "daily"])
        if offline:
            cmd.append("--offline")
        if jobs:
            cmd.extend(["-j", str(jobs)])
        env = os.environ.copy()
        # Use an independent final target so parallel development cannot replace
        # the candidate before it is copied. Cargo may reuse an intermediate cache.
        env.setdefault(
            "CARGO_BUILD_BUILD_DIR", env.get("CARGO_TARGET_DIR", str(ROOT / "target"))
        )
        env["CARGO_TARGET_DIR"] = str(work / "target")
        raw = run(*cmd, cwd=source, env=env)
        binaries = [
            item["executable"]
            for item in map(json.loads, raw.splitlines())
            if item["reason"] == "compiler-artifact"
            and item.get("executable")
            and item["target"]["name"] == "writer"
        ]
        require(len(binaries) == 1, "No unique writer executable")
        shutil.copy2(binaries[0], dist / "writer")
        env = {"HOME": str(work), "WRITER_DATA_DIR": str(work / "unused")}
        version = run(dist / "writer", "--version", cwd=work, env=env)
        require(not (work / "unused").exists(), "Version check opened a vault")
        meta = parse_version(version)
        require(meta["profile"] == profile, "Unexpected build profile")
        host = run("rustc", "-vV", cwd=source).split("host: ")[1].splitlines()[0]
        require(meta["target"] == host, "Build on the native target")
        for name in ICONS:
            shutil.copy2(source / "apps/writer/assets" / name, dist / name)
        for name in LAUNCHERS:
            shutil.copy2(source / "apps/writer/packaging" / name, dist / name)
        files = {name: digest(dist / name) for name in PAYLOAD}
        meta.update(
            {
                "commit": commit,
                "version_text": version,
                "writer_sha256": files["writer"],
                "archive_sha256": files["source.tar"],
                "source_files": len(inventory),
                "cargo": run("cargo", "-V", cwd=source),
            }
        )
        (dist / "release.json").write_text(
            json.dumps(meta, ensure_ascii=False, indent=2) + "\n"
        )
        files["release.json"] = digest(dist / "release.json")
        (dist / "SHA256SUMS").write_text(sums(files))
        verify(dist)
        require(not os.path.lexists(output), "Output directory already exists")
        dist.rename(output)
    return meta


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    create = actions.add_parser("build")
    create.add_argument("output", type=Path)
    create.add_argument("--profile", choices=("dev", "daily"), default="daily")
    create.add_argument("--offline", action="store_true")
    create.add_argument("-j", "--jobs", type=int)
    actions.add_parser("verify").add_argument("directories", nargs="+", type=Path)
    args = parser.parse_args()
    if args.action == "build":
        records = [build(args.output.absolute(), args.profile, args.offline, args.jobs)]
    else:
        records = compare(args.directories)
    for record in records:
        print(record["version_text"])
        print("commit", record["commit"], "writer sha256", record["writer_sha256"])


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"Candidate check failed · {error}")
