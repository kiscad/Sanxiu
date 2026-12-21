#!/usr/bin/env python3
"""Exercise a built Writer on a dedicated Xvfb, using only synthetic documents."""

import argparse
import hashlib
import json
import os
import select
import shutil
import sqlite3
import subprocess
import tempfile
from contextlib import closing, contextmanager
from datetime import UTC, datetime
from pathlib import Path
from time import monotonic, sleep
from unittest.mock import patch

from PIL import ImageChops, ImageGrab


def require(result, reason):
    if not result:
        raise AssertionError(reason)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def profile(root):
    env = {
        "LANG": "C.UTF-8",
        "SANXIU_PROFILE": "daily",
        "PATH": "/usr/bin:/bin",
        "XDG_SESSION_TYPE": "x11",
        "GDK_BACKEND": "x11",
        "LIBGL_ALWAYS_SOFTWARE": "1",
        "RUST_FONTCONFIG_DLOPEN": "1",
    }
    for name in (
        "HOME",
        "TMPDIR",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "WRITER_DATA_DIR",
    ):
        directory = root / name
        directory.mkdir(mode=0o700, parents=True)
        env[name] = str(directory)
    return env


@contextmanager
def process(cmd, env, cwd, **opts):
    with (cwd / "console.log").open("ab") as logs:
        opts.setdefault("stdout", logs)
        proc = subprocess.Popen(cmd, cwd=cwd, env=env, stderr=logs, **opts)
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


@contextmanager
def desktop(args, sandbox):
    env = profile(sandbox)
    # Ask Xvfb to print its *own* allocated display. Never inherit DISPLAY.
    with tempfile.TemporaryFile(dir=sandbox) as number:
        cmd = [
            args.xvfb,
            "-displayfd",
            str(number.fileno()),
            "-screen",
            "0",
            "1600x1000x24",
            "-nolisten",
            "tcp",
            "-noreset",
        ]
        with process(cmd, env, sandbox, pass_fds=(number.fileno(),)) as server:
            deadline = monotonic() + 8
            while True:
                line = os.pread(number.fileno(), 32, 0)
                if line.endswith(b"\n"):
                    break
                require(
                    server.poll() is None and monotonic() < deadline,
                    "Xvfb startup failed",
                )
                sleep(0.05)
            display = line.strip().decode()
            require(
                display.isdecimal() and server.poll() is None, "Invalid Xvfb display"
            )
            env["DISPLAY"] = ":" + display
            bus_cmd = ["dbus-daemon", "--session", "--nofork", "--print-address=1"]
            with process(bus_cmd, env, sandbox, stdout=subprocess.PIPE) as bus:
                require(select.select([bus.stdout], [], [], 5)[0], "No private D-Bus")
                address = bus.stdout.readline().decode().strip()
                require(address.startswith("unix:"), "Unexpected private D-Bus address")
                env["DBUS_SESSION_BUS_ADDRESS"] = address
                yield server, env


class Case:
    def __init__(self, args, sandbox, server, session, record):
        self.server = server
        self.root = sandbox / record["case"]
        self.env = profile(self.root)
        for key in ("DISPLAY", "DBUS_SESSION_BUS_ADDRESS"):
            self.env[key] = session[key]
        if args.icd:
            self.env["VK_DRIVER_FILES"] = str(args.icd)
        self.vault = Path(self.env["WRITER_DATA_DIR"])
        self.db = self.vault / "library.sqlite"
        self.binary = sandbox / "writer"
        self.output = args.output
        self.record = record
        self.window = None

    def run(self, *cmd, stdin=None, timeout=8):
        require(self.server.poll() is None, "Private Xvfb exited")
        return subprocess.run(
            cmd,
            text=True,
            input=stdin,
            capture_output=True,
            cwd=self.root,
            env=self.env,
            check=True,
            timeout=timeout,
        ).stdout.strip()

    def seed(self, *bodies):
        # Arguments describe on-screen order. Each CLI insertion goes first.
        for body in reversed(bodies):
            self.run(self.binary, "new-sheet", stdin=body)
        self.expect("seed", list(bodies))

    def rows(self):
        connection = sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True)
        try:
            return connection.execute("""
              SELECT s.deleted,s.head_rev,c.source FROM sheets s JOIN checkpoints c
                ON c.sheet_id=s.id AND c.rev=s.head_rev
                ORDER BY s.manual_order,s.created_at,s.rowid
            """).fetchall()
        finally:
            connection.close()

    def expect(self, label, live, deleted=None, timeout=6):
        wanted = live, deleted or []
        deadline = monotonic() + timeout
        while True:
            rows = self.rows()
            actual = (
                [body for gone, _, body in rows if not gone],
                [body for gone, _, body in rows if gone],
            )
            if wanted == actual or monotonic() > deadline:
                break
            sleep(0.06)
        self.record["checks"].append(
            {
                "step": label,
                "head_revs": [r[1] for r in rows],
                "live": len(actual[0]),
                "trashed": len(actual[1]),
                "expected_sha256": digest(json.dumps(wanted).encode()),
                "actual_sha256": digest(json.dumps(actual).encode()),
                "ok": wanted == actual,
            }
        )
        require(wanted == actual, f"{label} database mismatch")

    def geometry(self):
        data = self.run("xdotool", "getwindowgeometry", "--shell", self.window)
        fields = dict(row.split("=", 1) for row in data.splitlines())
        return tuple(int(fields[k]) for k in ("X", "Y", "WIDTH", "HEIGHT"))

    def shot(self, label):
        require(self.server.poll() is None, "Private Xvfb exited")
        x, y, width, height = self.geometry()
        require(
            x >= 0 and y >= 0 and x + width <= 1600 and y + height <= 1000,
            "Offscreen window",
        )
        # Explicit xdisplay forbids Pillow from falling back to another desktop.
        with patch.dict(os.environ, self.env, clear=True):
            image = ImageGrab.grab(
                (x, y, x + width, y + height), xdisplay=self.env["DISPLAY"]
            )
        path = self.output / f"{self.record['case']}-{label}.png"
        image.save(path)
        self.record["screenshots"].append(
            {
                "step": label,
                "file": path.name,
                "window": [x, y, width, height],
                "sha256": digest(path.read_bytes()),
            }
        )
        return image

    def before_focus(self, writer, log_start):
        """Allow a desktop integration to finish its handshake before synthetic focus."""

    @contextmanager
    def open(self, *, on_close=None):
        log = self.root / "console.log"
        log_start = log.stat().st_size if log.exists() else 0
        with process([self.binary], self.env, self.root) as writer:
            self.window = self.run(
                "xdotool",
                "search",
                "--sync",
                "--onlyvisible",
                "--pid",
                str(writer.pid),
                timeout=25,
            ).splitlines()[-1]
            self.before_focus(writer, log_start)
            self.run("xdotool", "windowfocus", "--sync", self.window)
            self.resize(1360, 840)
            sleep(0.55)
            try:
                yield
                self.key("ctrl+w")
                if on_close:
                    on_close()
                status = writer.wait(timeout=12)
                self.record["exit_codes"].append(status)
                require(status == 0, "Writer did not close cleanly")
            except Exception:
                if writer.poll() is None:
                    self.shot("failure")
                raise

    def resize(self, width, height):
        self.run(
            "xdotool", "windowsize", "--sync", self.window, str(width), str(height)
        )
        sleep(0.35)
        require(self.geometry()[2:] == (width, height), "Window resize rejected")

    def key(self, *keys):
        self.run("xdotool", "key", "--delay", "70", *keys)

    def type_text(self, text):
        self.run("xdotool", "type", "--delay", "60", text)

    def click(self, x, y, modifier=None, button=1):
        cmd = ["xdotool", "mousemove", "--window", self.window, str(x), str(y)]
        if modifier:
            cmd.extend(["keydown", modifier])
        cmd.extend(["click", str(button)])
        if modifier:
            cmd.extend(["keyup", modifier])
        self.run(*cmd)
        sleep(0.24)

    def merge(self):
        self.seed("aa", "bb", "cc")
        with self.open():
            self.shot("first")
            self.click(360, 108)
            self.click(360, 178, modifier="ctrl")
            self.click(360, 178, button=3)
            self.shot("menu")
            self.click(407, 322)
            self.expect("merged", ["aa\n\nbb", "cc"], ["bb"])
            self.key("Home", "x")
            sleep(0.4)
            self.expect("x", ["xaa\n\nbb", "cc"], ["bb"])
            self.key("y")
            sleep(0.5)
            self.expect("xy", ["xyaa\n\nbb", "cc"], ["bb"])
            self.shot("edited")
        with self.open():
            self.expect("reopened", ["xyaa\n\nbb", "cc"], ["bb"])
            self.shot("reopened")

    def filter(self):
        sheets = ["redapple", "secret", "redwood"]
        self.seed(*sheets)
        with closing(sqlite3.connect(self.db)) as db, db:
            # A legacy Material flag must no longer exclude the matching note.
            db.execute("""
                UPDATE sheets SET material=1 WHERE id IN
                (SELECT sheet_id FROM checkpoints WHERE source='redwood')
            """)
        with self.open():
            self.key("ctrl+l")
            sleep(0.2)
            self.type_text("red")
            sleep(0.45)
            self.shot("filtered")
            self.click(370, 115)
            self.click(370, 193, modifier="shift")
            self.shot("selection")
            self.key("ctrl+6")
            sleep(0.7)
            self.shot("preview")
            self.key("Return")
            deadline = monotonic() + 6
            while monotonic() < deadline:
                files = list((self.vault / "exports").glob("*.md"))
                if files:
                    break
                sleep(0.08)
            self.shot("saved")
            require(len(files) == 1, "Expected one Markdown output")
            expected = b"redapple\n\nredwood"
            actual = files[0].read_bytes()
            self.record["checks"].append(
                {
                    "step": "export",
                    "bytes": len(actual),
                    "expected_sha256": digest(expected),
                    "actual_sha256": digest(actual),
                    "ok": actual == expected,
                }
            )
            require(actual == expected, "Incorrect filtered output")
            self.key("Escape")
            sleep(0.25)
            self.expect("originals", sheets)

    def history(self):
        self.seed("draft")
        with self.open():
            # Ctrl+S drains the edit queue. No manual note versions are created.
            self.key("Home", "x", "ctrl+s")
            self.expect("saved", ["xdraft"])
            with closing(
                sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True)
            ) as db:
                count = db.execute("SELECT count(*) FROM versions").fetchone()[0]
            require(count == 0, "Ctrl+S created a version")
            self.record["checks"].append({"step": "no_versions", "ok": True})

            def backups_panel():
                self.key("F10", *(["Down"] * 8), "Return")
                sleep(0.3)

            backups_panel()
            self.shot("backups")
            self.key("n")
            deadline = monotonic() + 8
            while True:
                backups = list((self.vault / "backups").glob("bk-*/manifest.json"))
                if backups or monotonic() > deadline:
                    break
                sleep(0.08)
            require(len(backups) == 1, "Expected one verified backup")
            manifest = json.loads(backups[0].read_text())
            backup_db = backups[0].parent / "library.sqlite"
            require(
                digest(backup_db.read_bytes()) == manifest["db_sha256"],
                "Incorrect backup database hash",
            )
            self.record["checks"].append({"step": "backup", "ok": True})
            sleep(0.3)
            self.key("Escape", "Home", "y")
            self.expect("edited", ["yxdraft"])
            backups_panel()
            self.key("Down")
            sleep(0.55)
            self.shot("copy-preview")
            self.key("Return")
            self.expect("restored-copy", ["yxdraft", "xdraft"])
            sleep(0.4)
            self.key("Home", "q")
            self.expect("edited-copy", ["yxdraft", "qxdraft"])
            self.shot("copy")
        with self.open():
            self.expect("reopened", ["yxdraft", "qxdraft"])
            self.shot("reopened")

    def windows(self):
        self.seed("星光隐去，江面宽阔，只有两艘渡船在远处慢慢行驶。" * 14)
        with self.open():
            for width, height in [
                (1360, 840),
                (1024, 768),
                (880, 620),
                (640, 480),
                (1360, 840),
            ]:
                self.resize(width, height)
                label = (
                    f"{width}x{height}"
                    if len(self.record["screenshots"]) < 4
                    else "restored"
                )
                frame = self.shot(label)
                # Top-right controls should not disappear with compact layout.
                # Check three separate icon positions. A blank toolbar with
                # just the divider line is insufficient to pass this test.
                for offset in (97, 62, 27):
                    icon = frame.crop(
                        (width - offset - 8, 12, width - offset + 8, 34)
                    ).convert("L")
                    require(icon.getextrema()[0] < 190, "Missing titlebar control")
                # The jade bottle is the first item, before the library toggle.
                badge = frame.crop((10, 6, 36, 40)).convert("RGB")
                green = sum(
                    count
                    for count, (r, g, b) in badge.getcolors(badge.width * badge.height)
                    if g - r > 30 and g - b > 20
                )
                require(green > 80, "Missing green bottle on the left of the titlebar")
                self.record["checks"].append(
                    {"step": label, "icons": 3, "bottle_pixels": green, "ok": True}
                )
            self.key("ctrl+period")
            sleep(0.4)
            bare = self.shot("writing")
            self.key("Escape")
            sleep(0.4)
            restored = self.shot("exit")
            toolbar = (0, 0, 1360, 46)

            def changed(left, right):
                return ImageChops.difference(left, right).crop(toolbar).getbbox()

            require(changed(frame, bare), "Writing mode did not change titlebar")
            require(not changed(frame, restored), "Titlebar not restored after Escape")
            self.record["checks"].append({"step": "writing_mode_roundtrip", "ok": True})


def main(case_cls=Case, names=("merge", "filter", "windows", "history")):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "writer", nargs="?", type=Path, default=Path("target/release/writer")
    )
    parser.add_argument("--xvfb", default=shutil.which("Xvfb"))
    parser.add_argument("--icd", type=Path)
    parser.add_argument("--output", type=Path, help="New or empty output directory")
    parser.add_argument("--case", choices=names)
    args = parser.parse_args()
    if not args.xvfb:
        parser.error("Set --xvfb to the Xvfb executable")
    args.writer = args.writer.resolve(strict=True)
    args.xvfb = Path(args.xvfb).resolve(strict=True)
    if args.output is None:
        args.output = Path(tempfile.mkdtemp(prefix="writer-x11-report-"))
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    require(not any(args.output.iterdir()), "Output directory is not empty")
    print(f"Evidence {args.output}", flush=True)
    runs = []
    with tempfile.TemporaryDirectory(prefix="writer-x11-run-") as folder:
        sandbox = Path(folder)
        binary = sandbox / "writer"
        shutil.copy2(args.writer, binary)
        report = {
            "started": datetime.now(UTC).isoformat(),
            "cases": runs,
            "writer_sha256": digest(binary.read_bytes()),
            "server": "Xvfb 1600x1000x24",
            "icd": args.icd.name if args.icd else "system",
            "script_sha256": digest(Path(__file__).read_bytes()),
        }
        with desktop(args, sandbox) as (server, env):
            for name in [args.case] if args.case else names:
                record = {
                    "case": name,
                    "checks": [],
                    "screenshots": [],
                    "exit_codes": [],
                }
                runs.append(record)
                case = case_cls(args, sandbox, server, env, record)
                try:
                    getattr(case, name)()
                    record["status"] = "passed"
                except (
                    AssertionError,
                    OSError,
                    subprocess.SubprocessError,
                    sqlite3.Error,
                    ValueError,
                    RuntimeError,
                ) as exc:
                    record["status"] = "failed"
                    record["reason"] = str(exc).replace(str(sandbox), "<sandbox>")
                print(name, record["status"], record.get("reason", ""), flush=True)
                (args.output / "report.json").write_text(
                    json.dumps(report, indent=2) + "\n"
                )
    artifacts = sorted([*args.output.glob("*.png"), args.output / "report.json"])
    (args.output / "SHA256SUMS").write_text(
        "".join(f"{digest(item.read_bytes())}  {item.name}\n" for item in artifacts)
    )
    return int(any(run["status"] != "passed" for run in runs))


if __name__ == "__main__":
    raise SystemExit(main())
