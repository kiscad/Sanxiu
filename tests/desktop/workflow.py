#!/usr/bin/env python3
"""Private X11 smoke tests for blocked saves and real pointer drags. CLI follows x11.py."""

import sqlite3
from contextlib import closing, contextmanager
from pathlib import Path
from time import sleep

from PIL import ImageStat
from x11 import Case, digest, main, process, require


class WorkflowCase(Case):
    def __init__(self, *args):
        super().__init__(*args)
        self.record["workflow_sha256"] = digest(Path(__file__).read_bytes())

    def empty_library(self):
        self.run(self.binary, "list-sheets")
        self.expect("empty", [])

    def checkpoint(self, label, text, rev):
        self.expect(label, [text])
        check = self.record["checks"][-1]
        check["expected_revs"] = [rev]
        check["ok"] = check["head_revs"] == [rev]
        require(check["ok"], f"{label} expected revision {rev}")

    def first_sheet(self):
        self.key("ctrl+n")
        self.checkpoint("new", "", 0)
        sleep(0.45)
        return self.shot("empty")

    def prepend(self):
        self.seed("alpha", "bravo")
        with self.open():
            self.click(360, 178)
            self.key("ctrl+n")
            self.expect("empty_first", ["", "alpha", "bravo"])
            self.type_text("first")
            self.expect("typed_first", ["first", "alpha", "bravo"])
            self.key("ctrl+n")
            self.expect("newest_first", ["", "first", "alpha", "bravo"])
            self.type_text("second")
            self.expect("typed_second", ["second", "first", "alpha", "bravo"])
            self.shot("before_close")
        with self.open():
            self.expect("reopened", ["second", "first", "alpha", "bravo"])
            self.shot("reopened")
            # Clicking the first visible row must reach the newest draft.
            self.click(360, 108)
            self.key("Return", "End", "x")
            self.expect("first_row", ["secondx", "first", "alpha", "bravo"])

    @contextmanager
    def locked(self):
        with closing(sqlite3.connect(self.db, isolation_level=None)) as lock:
            lock.execute("BEGIN IMMEDIATE")
            try:
                yield
            finally:
                lock.rollback()

    def brightness(self, frame):
        return ImageStat.Stat(frame.crop((0, 0, 200, 40)).convert("L")).mean[0]

    def blocked(self, before):
        # Both key events are queued without polling the save state in between.
        self.key("x", "ctrl+w")
        sleep(0.35)
        self.checkpoint("before-receipt", "", 0)
        dimmed = self.shot("waiting")
        require(
            self.brightness(before) - self.brightness(dimmed) > 30,
            "Missing save barrier",
        )
        self.record["checks"].append({"step": "close_pending", "ok": True})

    def close(self):
        self.empty_library()
        # Case.open sends Ctrl+W on exit. This test must close from the first
        # shortcut alone, so explicitly own the process and await its exit.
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
            self.run("xdotool", "windowfocus", "--sync", self.window)
            self.resize(1360, 840)
            sleep(0.55)
            try:
                before = self.first_sheet()
                with self.locked():
                    self.blocked(before)
                    require(writer.poll() is None, "Closed before receipt")
                status = writer.wait(timeout=8)
                self.record["exit_codes"].append(status)
                require(status == 0, "Writer did not close cleanly")
            except Exception:
                if writer.poll() is None:
                    self.shot("failure")
                raise
        self.checkpoint("closed", "x", 1)
        with self.open():
            self.checkpoint("reopened", "x", 1)
            self.shot("reopened")

    def retry(self):
        self.empty_library()
        with self.open():
            before = self.first_sheet()
            with self.locked():
                self.blocked(before)
                self.key("Escape")
                sleep(0.35)
                cancelled = self.shot("cancelled")
                require(
                    abs(self.brightness(cancelled) - self.brightness(before)) < 15,
                    "Save barrier did not dismiss",
                )
                self.record["checks"].append({"step": "cancelled", "ok": True})
                # Force a real SQLITE_BUSY after the writer's 5s busy timeout.
                sleep(5.5)
                error = self.shot("error")
                require(self.error_banner(error), "No visible SQLite lock warning")
                self.checkpoint("unchanged", "", 0)
            self.key("ctrl+w")
            sleep(0.3)
            require(
                self.error_banner(self.shot("blocked-close")),
                "Close bypassed the unresolved write failure",
            )
            self.click(1200, 65)
            self.checkpoint("retried", "x", 1)
            require(
                not self.error_banner(self.shot("retried")),
                "Retry left warning visible",
            )
            # Retry must restore the editor focus without another click.
            self.key("ctrl+z")
            self.checkpoint("undone", "", 2)
            self.key("y")
            self.checkpoint("edited", "y", 3)
            self.shot("edited")
        with self.open():
            self.checkpoint("reopened", "y", 3)
            self.shot("reopened")

    @staticmethod
    def error_banner(frame):
        red, green, blue = ImageStat.Stat(frame.crop((600, 55, 900, 75))).mean[:3]
        return red > green + 90 and red > blue + 90

    def drag(self):
        sheets = ["alpha", "bravo", "charlie", "delta"]
        self.seed(*sheets)
        with self.open():
            self.click(360, 108)
            self.click(360, 260, modifier="ctrl")
            self.shot("selected")
            self.run(
                "xdotool",
                "mousemove",
                "--window",
                self.window,
                "360",
                "108",
                "mousedown",
                "1",
            )
            try:
                for y in (125, 160, 195, 230, 265, 300, 336):
                    self.run(
                        "xdotool", "mousemove", "--window", self.window, "360", str(y)
                    )
                    sleep(0.08)
                self.shot("dragging")
            finally:
                self.run("xdotool", "mouseup", "1")
            self.expect("reordered", ["bravo", "delta", "alpha", "charlie"])
            sleep(0.3)
            self.shot("dropped")
            self.key("ctrl+z")
            self.expect("undo", sheets)
            sleep(0.3)
            self.shot("undo")
        with self.open():
            self.expect("reopened", sheets)
            self.shot("reopened")

    def narrow(self):
        self.seed("blue", "red", "green")
        with self.open():
            self.resize(640, 480)
            self.key("ctrl+l")
            sleep(0.2)
            self.type_text("red")
            sleep(0.5)
            self.shot("filtered")
            self.click(125, 125)
            self.key("Return", "Home", "x")
            self.expect("edited", ["blue", "xred", "green"])
            self.shot("edited")
        with self.open():
            self.expect("reopened", ["blue", "xred", "green"])
            self.shot("reopened")

    def split(self):
        self.seed("alpha", "bravo")
        with self.open():
            self.click(360, 108)
            self.click(360, 178, button=3)
            self.shot("menu")
            self.click(410, 262)
            self.shot("split")
            self.key("Home", "x")
            self.expect("right", ["alpha", "xbravo"])
            self.click(650, 108)
            self.key("Home", "y")
            self.expect("left", ["yalpha", "xbravo"])
            self.shot("both")
            self.click(1050, 108)
            self.key("ctrl+z")
            self.expect("right-undo", ["yalpha", "bravo"])
            self.shot("undo")
        with self.open():
            self.expect("reopened", ["yalpha", "bravo"])
            self.shot("reopened")


if __name__ == "__main__":
    raise SystemExit(
        main(WorkflowCase, ("close", "retry", "drag", "narrow", "split", "prepend"))
    )
