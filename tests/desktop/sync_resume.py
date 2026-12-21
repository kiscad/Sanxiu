#!/usr/bin/env python3
"""Real idle interval on an isolated desktop. No changes to the system clock."""

from time import sleep

from sync_leave import LeaveCase
from x11 import main, require


class ResumeCase(LeaveCase):
    def resume(self):
        self.inactivity(False)

    def ssh_resume(self):
        self.inactivity(True)

    def inactivity(self, ssh):
        # B just published while A was closed. Hide only that publication
        # until the startup comparison has returned.
        new = self.prepare(ssh)
        staged = self.root / "waiting"
        new.rename(staged)
        self.select("a")
        with self.open():
            self.expect("original-at-launch", ["firstx"])
            sleep(1)
            staged.rename(new)
            self.run("xdotool", "mousemove", "--window", self.window, "614", "162")
            sleep(3)
            self.expect("no-early-sync", ["firstx"])
            print("Waiting for the five-minute inactivity threshold", flush=True)
            sleep(302)
            self.expect("still-idle", ["firstx"])
            self.run("xdotool", "mousemove", "--window", self.window, "708", "161")
            self.expect("received-on-return", ["firstxy"], timeout=8)
            self.shot("received-on-return")
            require(len(self.bundles()) == 3, "return created a redundant upload")


if __name__ == "__main__":
    raise SystemExit(main(ResumeCase, ("resume", "ssh_resume")))
