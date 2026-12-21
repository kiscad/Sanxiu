#!/usr/bin/env python3
"""Use disposable HOME, X11 and D-Bus to test two trusted daily candidates."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from time import monotonic, sleep

from x11 import desktop, require

PACKAGING = Path(__file__).resolve().parents[2] / "apps/writer/packaging"


def exercise(args, root, env):
    home = Path(env["HOME"])
    env["PATH"] = str(home / ".local/bin") + os.pathsep + env["PATH"]
    if args.icd:
        env["VK_DRIVER_FILES"] = str(args.icd.resolve(strict=True))
    launcher = (
        Path(env["XDG_DATA_HOME"]) / "applications/io.github.kiscad.Sanxiu.desktop"
    )
    vault = Path(env["WRITER_DATA_DIR"])

    def run(*cmd, stdin=None):
        return subprocess.check_output(
            cmd, env=env, cwd=root, text=True, input=stdin, timeout=30
        ).strip()

    signed = {}
    if args.signed:
        key = root / "disposable-release-key"
        public = Path(str(key) + ".pub")
        release = (sys.executable, "-B", PACKAGING / "release.py")
        run("/usr/bin/ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key)
        for sequence, candidate in enumerate((args.first, args.second), 1):
            package = root / f"offline-{sequence}.zip"
            run(
                *release,
                "sign",
                candidate,
                package,
                "--channel",
                "stable",
                "--sequence",
                str(sequence),
                "--private-key",
                key,
            )
            signed[candidate] = package

    def install(*cmd):
        if args.signed and cmd[0] in {"install", "rollback"}:
            action = "apply" if cmd[0] == "install" else "rollback"
            candidate = cmd[1] if action == "apply" else args.first
            run(
                *release,
                action,
                signed[candidate],
                "--channel",
                "stable",
                "--trusted-key",
                public,
            )
        else:
            run(sys.executable, "-B", PACKAGING / "linux.py", *cmd)

    def launch(candidate):
        report = json.loads((candidate / "release.json").read_text())
        require(
            run("writer", "--version") == report["version_text"], "CLI build mismatch"
        )
        install("check")
        with (root / "console.log").open("ab") as log:
            subprocess.run(
                ["gio", "launch", launcher],
                env=env,
                cwd=root,
                check=True,
                stdout=log,
                stderr=log,
                timeout=8,
            )
        window = run(
            "xdotool", "search", "--sync", "--onlyvisible", "--name", "Sanxiu"
        ).splitlines()[-1]
        pid = int(run("xdotool", "getwindowpid", window))
        process = Path(f"/proc/{pid}/exe")
        actual = hashlib.sha256(process.read_bytes()).hexdigest()
        require(actual == report["writer_sha256"], "Launched the wrong executable")
        run("xdotool", "windowfocus", "--sync", window)
        sleep(1)
        run("xdotool", "key", "ctrl+w")
        deadline = monotonic() + 10
        while process.exists() and monotonic() < deadline:
            sleep(0.05)
        require(not process.exists(), "Application did not exit")
        print("CLI and desktop", report["build"], actual)

    install("install", args.first)
    note = run("writer", "new-sheet", stdin="跨版本演练")

    def read_note():
        return json.loads(run("writer", "read-note", note, "--json"))

    expected = read_note()
    require(
        expected["id"] == note and expected["markdown"].strip() == "跨版本演练",
        "Unexpected initial note",
    )
    steps = [
        (None, args.first),
        ("install", args.second),
        ("rollback", args.first),
    ]
    if args.signed:
        # Reuse the already enrolled ZIP and sequence before a third device joins.
        steps.append(("install", args.second))
    for action, version in steps:
        if action == "install":
            install(action, version)
        elif action:
            install(action)
        launch(version)
        require(read_note() == expected, "Note, revision or metadata changed")
    db = vault / "library.sqlite"
    before = db.read_bytes()
    install("uninstall")
    require(db.read_bytes() == before, "Uninstall touched the vault")
    require(not os.path.lexists(launcher), "Launcher left behind")
    require(not os.path.lexists(home / ".local/bin/writer"), "CLI left behind")
    if args.signed:
        print("Note preserved after upgrade, rollback, signed reapply and uninstall")
    else:
        print("Note preserved after upgrade, rollback and uninstall")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("first", type=Path)
    parser.add_argument("second", type=Path)
    parser.add_argument("--xvfb", default=shutil.which("Xvfb") or "Xvfb")
    parser.add_argument("--icd", type=Path)
    parser.add_argument(
        "--signed",
        action="store_true",
        help="Verify signed upgrade, rollback and reapplication of the same package",
    )
    args = parser.parse_args()
    args.first = args.first.resolve(strict=True)
    args.second = args.second.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="sanxiu-install-") as tmp:
        root = Path(tmp)
        with desktop(args, root) as (_, env):
            exercise(args, root, env)
