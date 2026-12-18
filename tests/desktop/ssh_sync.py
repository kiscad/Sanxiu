#!/usr/bin/env python3
"""Exercise the SSH handoff in isolated profiles with a local remote shell."""

import json
from pathlib import Path
from time import monotonic, sleep

from x11 import Case, main, require


class SshCase(Case):
    def check(self, label, predicate, timeout=5):
        until = monotonic() + timeout
        while not predicate():
            require(monotonic() < until, label)
            sleep(0.1)
        self.record["checks"].append({"step": label, "ok": True})

    def setup(self):
        self.remote = self.root / "vps"
        self.config = Path(self.env["XDG_CONFIG_HOME"]) / "ulysses-rust/sync"
        bindir = self.root / "bin"
        bindir.mkdir()
        self.env["PATH"] = str(bindir) + ":/usr/bin:/bin"
        ssh = bindir / "ssh"
        ssh.write_text("""#!/bin/sh
set -eu
if test -e "$TMPDIR/offline"; then
    touch "$TMPDIR/retry"
    exit 255
fi
for a in "$@"; do script=$a; done
case "$script" in *"$(dirname "$TMPDIR")/vps"*) ;; *) exit 5;; esac
exec sh -c "$script"
""")
        ssh.chmod(0o700)

    def connect(self):
        self.key("ctrl+shift+s")
        sleep(0.3)
        self.click(500, 167)
        self.click(570, 207)
        self.type_text("test:" + str(self.remote))
        self.click(400, 326)
        sleep(0.4)

    def snapshots(self):
        return list(self.remote.glob("*.bundle"))

    def automatic(self):
        return sum(
            json.loads(path.read_text())["automatic"]
            for path in self.config.glob("*.json")
        )

    def ssh_sync(self):
        self.setup()
        self.seed("First note")
        first = self.vault
        with self.open():
            self.connect()
            self.shot("new")
            require(not self.remote.exists(), "Unexpected automatic upload")
            self.click(940, 366)
            self.click(411, 388)
            self.check("publish", lambda: len(self.snapshots()) == 1)
            sleep(0.35)
            self.click(510, 324)
            self.check("enable", lambda: self.automatic() == 1)
            self.key("Escape")
            self.key("ctrl+End", "x")
            self.expect("local-save", ["First notex"])
            self.check("auto-publish", lambda: len(self.snapshots()) == 2, 18)
            sleep(0.5)

        self.vault = self.root / "second"
        self.env["WRITER_DATA_DIR"] = str(self.vault)
        self.db = self.vault / "library.sqlite"
        self.seed("Other computer")
        with self.open():
            self.connect()
            self.shot("second")
            self.click(940, 408)
            self.shot("confirm")
            self.click(432, 415)
            sleep(0.8)
            self.shot("applied")
            self.expect("download", ["First notex"])
            self.key("Escape", "ctrl+End", "y")
            self.expect("handoff", ["First notexy"])
            self.key("ctrl+shift+s")
            sleep(0.3)
            self.click(400, 326)
            self.check("send-back", lambda: len(self.snapshots()) == 3)
            sleep(0.5)
            self.key("Escape")

        self.vault = first
        self.env["WRITER_DATA_DIR"] = str(first)
        self.db = self.vault / "library.sqlite"
        with self.open():
            tmp = Path(self.env["TMPDIR"])
            offline = tmp / "offline"
            offline.touch()
            self.check("temporary-network-failure", (tmp / "retry").exists, 15)
            offline.unlink()
            sleep(0.5)
            self.shot("offline")
            self.expect("auto-receive", ["First notexy"], timeout=49)
            sleep(0.8)
            self.shot("received")
            self.key("ctrl+End", "z")
            self.expect("edit-after-apply", ["First notexyz"])
            # Leave immediately with edits that the next timer has not sent.
        self.check("upload-before-close", lambda: len(self.snapshots()) == 4)
        with self.open():
            self.expect("resume-after-close", ["First notexyz"])
            offline.touch()
            self.key("ctrl+End", "q")
            self.expect("offline-save", ["First notexyzq"])
            self.key("ctrl+w")
            sleep(0.6)
            self.shot("offline-close")
            offline.unlink()
            self.key("ctrl+shift+s")
            sleep(0.3)
            self.click(510, 324)
            self.check("disable", lambda: self.automatic() == 0)
            self.key("Escape")
        require(len(self.snapshots()) == 4, "Unexpected republish")


if __name__ == "__main__":
    main(SshCase, ("ssh_sync",))
