#!/usr/bin/env python3
"""Build actual v1 and current storage code in isolation and try a rollback."""

import argparse
import base64
import hashlib
import os
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
V1 = "68dbeefb4ce2a689124086b457d41433d6d795a3"
PIXEL = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="


def sources(work, rev, label):
    src = work / label
    src.mkdir()
    project = ["Cargo.toml", "Cargo.lock", "apps", "crates", "xtask"]
    if label != "v1":
        project.append("vendor")
    tree = subprocess.check_output(["git", "archive", rev, *project], cwd=ROOT)
    subprocess.run(["tar", "-xf", "-"], input=tree, cwd=src, check=True)
    examples = src / "crates/writer-store/examples"
    examples.mkdir(exist_ok=True)
    shutil.copyfile(HERE / f"{label}.rs", examples / f"{label}_drill.rs")
    shared = examples / "common"
    shared.mkdir()
    shutil.copyfile(HERE / "common.rs", shared / "mod.rs")
    (shared / "pixel.png").write_bytes(base64.b64decode(PIXEL))
    return src


def run(src, action, root):
    env = dict(os.environ)
    env.update(
        TMPDIR=str(root),
        XDG_CONFIG_HOME=str(root / "config"),
        WRITER_DATA_DIR=str(root / "private"),
    )
    subprocess.run(
        [
            "cargo",
            "run",
            "--locked",
            "--quiet",
            "-p",
            "writer-store",
            "--example",
            f"{src.name}_drill",
            "--",
            action,
            str(root),
        ],
        cwd=src,
        env=env,
        check=True,
    )


def archived_member(member):
    # Do not include a username, machine-specific ownership or SQLite scratch files.
    if member.name.endswith("-wal"):
        if member.size != 0:
            raise RuntimeError("Unexpected uncheckpointed backup")
        return None
    if member.name.endswith("-shm"):
        return None
    member.uid = member.gid = 0
    member.uname = member.gname = ""
    return member


def drill(output):
    rev = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
    ).strip()
    print(f"old={V1} current={rev}", flush=True)
    with tempfile.TemporaryDirectory(prefix="sanxiu-drill-") as stage:
        work = Path(stage)
        old, current = sources(work, V1, "v1"), sources(work, rev, "v2")
        with tempfile.TemporaryDirectory(dir=work) as live:
            live = Path(live)
            run(old, "create", live)
            run(current, "upgrade", live)
            archive = live / "archive"
            saved = (archive / "old-id").read_text()
            shutil.copytree(live / "vault/backups" / saved, archive / saved)
            run(old, "check-downgrade", live)
            run(current, "verify-live", live)
            bundle = work / "synthetic.tar.gz"
            with tarfile.open(bundle, "x:gz") as packed:
                packed.add(archive, arcname="archive", filter=archived_member)
        # The original data and every active connection are now gone.
        with tempfile.TemporaryDirectory(dir=work) as restored:
            restored = Path(restored)
            with tarfile.open(bundle, "r:gz") as packed:
                packed.extractall(restored, filter="data")
            run(old, "rollback", restored)
            run(current, "restore", restored)
        if output:
            # Publish only after both independent restores have succeeded.
            with output.open("xb") as stream:
                stream.write(bundle.read_bytes())
        print("archive_sha256=" + hashlib.sha256(bundle.read_bytes()).hexdigest())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--archive", type=Path, help="Keep the synthetic .tar.gz at a new path"
    )
    args = parser.parse_args()
    drill(args.archive)
