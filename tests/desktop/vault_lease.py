#!/usr/bin/env python3
"""Exercise two real processes on one vault without using the host desktop."""

from time import sleep

from x11 import Case, main, process, require


class LeaseCase(Case):
    def exclusive(self):
        self.seed("from Aba")
        with process([self.binary], self.env, self.root) as owner:
            first = self.run(
                "xdotool", "search", "--sync", "--onlyvisible", "--pid",
                str(owner.pid), timeout=25
            ).splitlines()[-1]
            self.run("xdotool", "windowfocus", "--sync", first)
            sleep(0.8)
            alias = self.root / "alias"
            alias.symlink_to(self.vault)
            self.env["WRITER_DATA_DIR"] = str(alias)
            with self.open():
                title = self.run("xdotool", "getwindowname", self.window)
                require("Read only" in title, "Duplicate did not open in preview")
                self.shot("read-only")
                self.key("ctrl+End", "x", "ctrl+s")
                sleep(0.5)
                self.expect("preview-cannot-write", ["from Aba"])
                owner.kill()
                owner.wait(timeout=5)
                self.key("Return")
                sleep(1.0)
                self.key("ctrl+End", "y", "ctrl+s")
                self.expect("take-over-after-crash", ["from Abay"])
        with self.open():
            self.expect("clean-reopen", ["from Abay"])
            self.key("ctrl+End", "z", "ctrl+s")
            self.expect("edit-after-reopen", ["from Abayz"])


if __name__ == "__main__":
    raise SystemExit(main(LeaseCase, ("exclusive",)))
