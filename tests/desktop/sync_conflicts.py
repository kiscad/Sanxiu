#!/usr/bin/env python3
"""Choose a different winner for each note on two isolated desktop profiles."""

import sqlite3
from contextlib import closing
from time import sleep

from drive import RCLONE, DriveCase
from x11 import main, require


class ConflictCase(DriveCase):
    def review(self, step):
        self.shot(step)

    def cancel_confirmation(self):
        self.click(517, 353)

    def confirm_merge(self):
        self.click(425, 352)

    def change(self, suffix):
        for name in ("alpha", "beta"):
            self.key("ctrl+o", "ctrl+a")
            self.type_text(name)
            sleep(0.3)
            self.key("Return", "ctrl+End", suffix)
            sleep(0.25)
        self.expect("independent-edits-" + suffix, ["alpha" + suffix, "beta" + suffix])

    def mixed(self):
        self.peers = {}
        self.remote = self.root / "remote"
        self.remote.mkdir()
        tool = self.root / "bin/rclone"
        tool.parent.mkdir()
        tool.write_text(RCLONE)
        tool.chmod(0o700)

        self.select("a")
        self.seed("alpha", "beta")
        with closing(sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True)) as db:
            first = db.execute(
                "SELECT title FROM sheet_index ORDER BY sheet_id LIMIT 1"
            ).fetchone()[0]
        with self.open():
            self.connect("a")
            self.click(944, 295)
            self.upload("created", 325)

        self.select("b")
        self.seed("scratch")
        with self.open():
            self.connect("b")
            self.click(944, 335)
            self.click(438, 351)
            self.expect("joined", ["alpha", "beta"])
            sleep(0.45)
            self.click(406, 294)  # Do not publish B on normal close.
            self.key("Escape")
            self.change("b")
        self.select("a")
        with self.open():
            self.change("a")
            self.key("ctrl+shift+s")
            sleep(0.25)
            self.upload("a-published", 250)

        self.select("b")
        with self.open():
            sleep(1.4)
            self.key("ctrl+shift+s")
            sleep(0.5)
            self.click(400, 250)
            sleep(3.2)  # Wait for the manual comparison before choosing a default.
            self.review("preview")
            self.click(537, 324)  # All notes default to local.
            self.click(697, 404)  # The first note takes the remote edit.
            self.click(431, 362)
            self.shot("next")
            self.click(562, 404)  # Override the second, then reset it.
            self.click(458, 404)
            self.click(429, 446)
            self.review("pending")
            self.expect("still-local", ["alphab", "betab"])
            self.cancel_confirmation()
            self.click(442, 363)  # Back to the first note with its override.
            self.shot("back")
            self.expect("cancel-keeps-drafts", ["alphab", "betab"])
            require(len(self.bundles()) == 2, "preview published a resolution")
            self.click(427, 445)
            self.confirm_merge()
            wanted = [
                name + ("a" if name == first else "b") for name in ("alpha", "beta")
            ]
            self.expect("mixed-resolution", wanted)
            self.wait("one-publication", lambda: len(self.bundles()) == 3)
            self.shot("applied")
            self.key("Escape")
        self.select("a")
        with self.open():
            self.expect("other-device-received", wanted)
            require(len(self.bundles()) == 3, "reopening duplicated the merge")


if __name__ == "__main__":
    raise SystemExit(main(ConflictCase, ("mixed",)))
