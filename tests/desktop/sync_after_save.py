#!/usr/bin/env python3
"""Observe real auto-handoff timers without enabling the ten-second SSH poll."""

import json
from time import monotonic, sleep

from drive import RCLONE, DriveCase
from x11 import main, require


class HandoffCase(DriveCase):
    def after_save(self):
        self.peers = {}
        self.remote = self.root / "remote"
        self.remote.mkdir()
        tool = self.root / "bin/rclone"
        tool.parent.mkdir()
        tool.write_text(RCLONE)
        tool.chmod(0o700)
        self.select("a")
        self.seed("from A")
        with self.open():
            self.connect("a")
            self.click(944, 295)
            self.upload("initial", 325)
            self.key("ctrl+End", "x")
            self.expect("first-save", ["from Ax"])
            sleep(3)
            self.key("y")
            self.expect("second-save", ["from Axy"])
            start = monotonic()
            sleep(3)
            require(len(self.bundles()) == 1, "debounce did not reset")
            self.shot("pending")
            self.wait("auto-published", lambda: len(self.bundles()) == 2)
            self.record["seconds_after_local_save"] = round(monotonic() - start, 2)
            sleep(0.55)
            self.shot("confirmed")
            self.key("ctrl+shift+s")
            sleep(0.3)
            self.click(400, 296)
            self.wait("opted-out", lambda: self.config()["disable_on_return"])
            self.key("Escape", "ctrl+End", "z")
            self.expect("local-only-save", ["from Axyz"])
            sleep(7)
            require(len(self.bundles()) == 2, "opt-out uploaded edits")
        with self.open():
            self.expect("pending-after-restart", ["from Axyz"])
            sleep(1)
            self.shot("pending-after-restart")
            require(len(self.bundles()) == 2, "opt-out lost across restart")
            self.key("ctrl+shift+s")
            sleep(0.3)
            self.click(400, 296)
            self.wait("re-enabled", lambda: not self.config()["disable_on_return"])
            self.key("Escape")
            self.wait("caught-up", lambda: len(self.bundles()) == 3)
            sleep(1)
        self.select("b")
        self.seed("temporary")
        with self.open():
            self.connect("b")
            self.accept("b", "temporary", "from Axyz")
            self.key("Escape")
            sleep(1)
        require(len(self.bundles()) == 3, "download caused redundant publication")
        self.record["checks"].append({"step": "no-extra-versions", "ok": True})

    def config(self):
        (path,) = self.state.glob("*.json")
        return json.loads(path.read_text())


if __name__ == "__main__":
    raise SystemExit(main(HandoffCase, ("after_save",)))
