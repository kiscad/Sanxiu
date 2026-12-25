#!/usr/bin/env python3
"""Run the 50 KiB toolbar benchmark with a real desktop in a private Xvfb."""

import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from time import monotonic

BASE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BASE.parents[1] / "tests" / "desktop"))
from x11 import desktop, process


def benchmark(args):
    node = shutil.which("node")
    chrome = subprocess.check_output(
        [node, "-p", "require('playwright').chromium.executablePath()"],
        cwd=BASE,
        text=True,
    ).strip()
    with tempfile.TemporaryDirectory(prefix="sanxiu-capture-perf-") as work:
        root = Path(work)
        binary = root / "writer"
        shutil.copy2(args.binary, binary)
        with desktop(args, root) as (_, env):
            env["SANXIU_PROFILE"] = "dev"
            env["SANXIU_TEST_CHROME"] = chrome
            env["SANXIU_TEST_ENTRY"] = "shortcut" if args.shortcut else "toolbar"

            def run(*cmd, stdin=None):
                return subprocess.check_output(
                    cmd, env=env, cwd=root, text=True, input=stdin, timeout=25
                ).strip()

            run(binary, "new-sheet", stdin="Isolated browser benchmark")
            run(binary, "capture", "bind")
            run(sys.executable, "-IB", BASE / "host/install.py", "--browser", "testing")
            if args.pinned:
                # Simulate the documented setup step only in a fresh, private
                # browser profile. The extension API verifies the visible state.
                chrome_dir = Path(env["XDG_CONFIG_HOME"]) / "google-chrome-for-testing"
                assert chrome_dir.resolve().is_relative_to(root.resolve())
                default = chrome_dir / "Default"
                default.mkdir()
                profile = {
                    "extensions": {
                        "pinned_extensions": ["dmdedkekfpkdalpdbgkccmdmflcooklo"]
                    }
                }
                (default / "Preferences").write_text(json.dumps(profile))
                env["SANXIU_TEST_ENTRY"] += "-pinned"
            start = monotonic()
            with process([binary], env, root) as app:
                window = run(
                    "xdotool",
                    "search",
                    "--sync",
                    "--onlyvisible",
                    "--pid",
                    str(app.pid),
                ).splitlines()[-1]
                startup_ms = round((monotonic() - start) * 1000, 1)
                env["SANXIU_TEST_WRITER_PID"] = str(app.pid)
                output = subprocess.check_output(
                    [node, "tests/benchmark.mjs"],
                    env=env,
                    cwd=BASE,
                    text=True,
                    timeout=200,
                )
                report = json.loads(output)
                report["desktopStartupMs"] = startup_ms
                run("xdotool", "windowfocus", "--sync", window)
                run("xdotool", "key", "ctrl+w")
                if app.wait(timeout=15) != 0:
                    raise RuntimeError("writer failed to exit")
            rows = json.loads(run(binary, "capture", "list"))
            if len([row for row in rows if not row["trashed"]]) != 30:
                raise RuntimeError("Unexpected number of retained articles")
            report["retainedAfterUndo"] = 30
            print(json.dumps(report, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--xvfb", default="Xvfb")
    parser.add_argument(
        "--pinned",
        action="store_true",
        help="Pin the dev extension in the isolated browser",
    )
    parser.add_argument(
        "--shortcut",
        action="store_true",
        help="Use the default keyboard shortcut in the isolated X display",
    )
    benchmark(parser.parse_args())
