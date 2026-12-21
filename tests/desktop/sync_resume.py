#!/usr/bin/env python3
"""Real idle interval on an isolated desktop. No changes to the system clock."""

from time import sleep

from drive import RCLONE, DriveCase
from x11 import main, require


class ResumeCase(DriveCase):
    def resume(self):
        self.peers = {}
        self.remote = self.root / "remote"
        self.remote.mkdir()
        tool = self.root / "bin/rclone"
        tool.parent.mkdir()
        tool.write_text(RCLONE)
        tool.chmod(0o700)
        self.select("a")
        self.seed("first")
        with self.open():
            self.connect("a")
            self.click(944, 295)
            self.upload("initial", 325)
        old = self.bundles()
        self.select("b")
        self.seed("empty")
        with self.open():
            self.connect("b")
            self.accept("second", "empty", "first")
            self.key("Escape", "ctrl+End", "b")
            self.expect("edit", ["firstb"])
            self.key("ctrl+shift+s")
            sleep(0.3)
            self.upload("next", 250)
        (new,) = self.bundles() - old
        staged = self.root / "waiting"
        new.rename(staged)
        self.select("a")
        with self.open():
            self.expect("original-at-launch", ["first"])
            sleep(1)
            staged.rename(new)
            self.run("xdotool", "mousemove", "--window", self.window, "614", "162")
            sleep(3)
            self.expect("no-early-sync", ["first"])
            print("Waiting for the five-minute inactivity threshold", flush=True)
            sleep(302)
            self.expect("still-idle", ["first"])
            self.run("xdotool", "mousemove", "--window", self.window, "708", "161")
            self.expect("received-on-return", ["firstb"], timeout=8)
            self.shot("received-on-return")
            require(len(self.bundles()) == 2, "return created a redundant upload")


if __name__ == "__main__":
    raise SystemExit(main(ResumeCase, ("resume",)))
