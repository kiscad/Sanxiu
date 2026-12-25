#!/usr/bin/env python3
"""Exercise real close, offline decisions and a lost acknowledgement over SSH."""

from time import sleep

from ssh_sync import SshCase
from x11 import main, require

SSH = r"""#!/bin/sh
set -eu
r=$SANXIU_TEST_ROOT
for a in "$@"; do script=$a; done
case "$script" in *"$r/remote"*) ;; *) exit 5;; esac
if test -e "$r/offline"; then touch "$r/contact"; exit 255; fi
sh -c "$script"
if test -e "$r/drop" && test "$(find "$r/remote" -name '*.bundle' | wc -l)" -ge 4; then
    touch "$r/offline" "$r/contact"
    exit 255
fi
"""


class LeaveCase(SshCase):
    def prepare(self):
        self.peers = {}
        self.remote = self.root / "remote"
        self.env["SANXIU_TEST_ROOT"] = str(self.root)
        self.offline = self.root / "offline"
        self.contact = self.root / "contact"
        self.drop = self.root / "drop"
        bindir = self.root / "bin"
        bindir.mkdir()
        tool = bindir / "ssh"
        tool.write_text(SSH)
        tool.chmod(0o700)
        self.select("a")
        self.seed("first")
        with self.open():
            SshCase.connect(self, create=True)
            self.click(940, 366)
            self.click(411, 388)
            self.wait("created", lambda: len(self.bundles()) == 1 and any(self.state.glob("*.json")))
            self.key("Escape")
            self.key("ctrl+End", "x")  # No wait for a disk write or background timer.
        self.wait("sent-before-exit", lambda: len(self.bundles()) == 2)
        initial = self.bundles()
        self.select("b")
        self.seed("empty")
        with self.open():
            SshCase.connect(self)
            self.click(940, 408)
            self.click(432, 415)
            self.expect("joined", ["firstx"])
            sleep(0.55)
            self.key("Escape", "ctrl+End", "y")
        self.wait("quick-handoff", lambda: len(self.bundles()) == 3)
        self.select("a")
        (published,) = self.bundles() - initial
        return published

    def bundles(self):
        return set(self.remote.glob("*.bundle"))

    def ssh_leave(self):
        self.prepare()
        self.offline.touch()

        def retry():
            self.wait("lost-ack", lambda: self.contact.exists() and self.offline.exists())
            sleep(0.8)
            self.shot("unconfirmed")
            require(len(self.bundles()) == 4, "lost acknowledgement created extra versions")
            self.drop.unlink()
            self.offline.unlink()
            self.contact.unlink()
            self.key("r")

        with self.open(on_close=retry):
            self.wait("offline-start", self.contact.exists)
            self.expect("old-draft-kept", ["firstx"])
            self.contact.unlink()
            self.offline.unlink()
            self.expect("retried-received", ["firstxy"], timeout=46)
            sleep(0.35)
            self.drop.touch()
            self.key("ctrl+End", "z")
        require(len(self.bundles()) == 4, "retry duplicated an acknowledged upload")

        def leave():
            self.wait("unreachable", self.contact.exists)
            sleep(0.7)
            self.shot("stay-local")
            self.key("l")

        with self.open(on_close=leave):
            sleep(1.4)
            self.offline.touch()
            self.key("ctrl+End", "q")
        self.expect("local-after-close", ["firstxyzq"])
        require(len(self.bundles()) == 4, "offline close published data")
        self.offline.unlink()
        with self.open():
            self.wait("restart-shipped-pending-copy", lambda: len(self.bundles()) == 5)
            sleep(1.2)
        self.select("b")
        with self.open():
            self.expect("received-all", ["firstxyzq"], timeout=8)
            sleep(0.6)
        require(len(self.bundles()) == 5, "reopening caused a duplicate publication")


if __name__ == "__main__":
    raise SystemExit(main(LeaveCase, ("ssh_leave",)))
