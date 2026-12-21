#!/usr/bin/env python3
"""Two isolated Writer desktops and a local stand-in for rclone. No network."""

import json
from pathlib import Path
from time import monotonic, sleep

from sync_fixture import attach
from x11 import Case, main, profile, require

# Only the fake remote is shared between the two profiles.
RCLONE = r"""#!/usr/bin/python3
import json
from pathlib import Path
import shutil
import sys

root = Path(__file__).parent.parent / "remote"
flag, config, op, src, *args = sys.argv[1:]
config = Path(config)
assert flag == "--config" and "scope = drive.file" in config.read_text()

def remote(name):
    assert name.startswith("sanxiu:")
    path = (root / name.removeprefix("sanxiu:")).resolve()
    assert path.is_relative_to(root)
    return path

if op == "config":
    assert src == "update" and args[0] == "sanxiu"
    assert not config.parent.parent.joinpath("rclone.conf").exists()
    with config.open("a") as f:
        print('token = {"refresh_token":"fake-refresh-token"}', file=f)
elif op == "lsjson":
    print(json.dumps([dict(Name=p.name, IsDir=p.is_dir(), Size=p.stat().st_size)
                      for p in remote(src).iterdir()]))
elif op == "mkdir":
    remote(src).mkdir()
elif op == "copyto":
    assert "--immutable" in args
    with remote(args[0]).open("xb") as f, open(src, "rb") as data:
        shutil.copyfileobj(data, f)
elif op == "cat":
    assert args[0] == "--count"
    with remote(src).open("rb") as f:
        sys.stdout.buffer.write(f.read()[:int(args[1])])
else:
    raise ValueError(op)
"""


class DriveCase(Case):
    def wait(self, label, ok):
        end = monotonic() + 5
        while not ok() and monotonic() < end:
            sleep(0.06)
        passed = bool(ok())
        self.record["checks"].append({"step": label, "ok": passed})
        require(passed, label)
        sleep(0.2)

    def select(self, peer):
        if peer not in self.peers:
            self.peers[peer] = profile(self.root / peer)
        self.env.update(self.peers[peer])
        self.env["PATH"] = str(self.root / "bin") + ":/usr/bin:/bin"
        self.vault = Path(self.env["WRITER_DATA_DIR"])
        self.db = self.vault / "library.sqlite"
        config = Path(self.env["XDG_CONFIG_HOME"]) / "ulysses-rust"
        self.token = config / "google-drive/rclone.conf"
        self.state = config / "sync"

    def connect(self, peer):
        self.key("ctrl+shift+s")
        sleep(0.3)
        self.shot(peer + "-offline")
        self.click(433, 255)
        self.wait(
            peer + "-signed-in",
            lambda: self.token.is_file() and self.token.stat().st_mode & 0o077 == 0,
        )
        self.shot(peer + "-connected")
        if peer == "a":
            self.click(398, 250)
            sleep(0.45)
            self.shot("empty-join")
            require(not self.bundles() and not list(self.state.glob("*.json")),
                    "joining an empty repository changed the binding or remote")
            self.click(528, 250)
        else:
            self.click(528, 250)
            sleep(0.45)
            self.shot(peer + "-refuse-create")
            require(not list(self.state.glob("*.json")), "create bound an existing repository")
            self.click(398, 250)
        sleep(0.75)
        self.shot(peer + "-review")
        require(not list(self.state.glob("*.json")), "a preview must not bind a vault")

    def bundles(self):
        return set(self.remote.glob("Sanxiu/*.bundle"))

    def upload(self, label, y):
        # Publishing a file precedes the final list check. Wait until Writer
        # has also persisted the new base before asking the window to close.
        def bases():
            return [p.read_bytes() for p in self.state.glob("*.json")]

        seen = self.bundles()
        original = bases()
        self.click(400, y)
        self.wait(
            label, lambda: len(self.bundles() - seen) == 1 and bases() != original
        )
        self.shot(label)
        self.key("Escape")

    def accept(self, label, old, new):
        before = set(self.vault.glob("backups/*/manifest.json"))
        self.click(944, 335)
        self.shot(label + "-confirm")
        self.expect(label + "-still-local", [old])
        self.click(438, 351)
        self.expect(label + "-received", [new])
        self.wait(
            label + "-locked-backup",
            lambda: any(
                json.loads(p.read_text()).get("manual_locked")
                for p in set(self.vault.glob("backups/*/manifest.json")) - before
            ),
        )
        self.shot(label + "-result")

    def drive(self):
        self.peers = {}
        self.remote = self.root / "remote"
        self.remote.mkdir()
        tool = self.root / "bin/rclone"
        tool.parent.mkdir()
        tool.write_text(RCLONE)
        tool.chmod(0o700)

        self.select("a")
        self.seed("from A")
        attachment, data = attach(self)
        with self.open():
            self.connect("a")
            self.click(944, 295)
            self.shot("a-confirm")
            require(not self.bundles(), "unexpected upload before confirmation")
            self.upload("a-uploaded", 325)
        (initial,) = self.bundles()

        self.select("b")
        self.seed("from B")
        with self.open():
            self.connect("b")
            self.accept("b", "from B", "from A")
            self.key("Escape", "ctrl+End", "b")
            self.expect("edit-after-restore", ["from Ab"])
            self.key("ctrl+shift+s")
            sleep(0.2)
            self.upload("b-uploaded", 250)
        other_token = self.token

        self.select("a")
        with self.open():
            self.expect("startup-download", ["from Ab"])
            sleep(0.35)
            self.key("ctrl+End", "a")
            self.expect("independent-local-edit", ["from Aba"])
            self.key("ctrl+shift+s")
            sleep(0.3)
            self.shot("restarted")
            self.click(610, 250)
            sleep(1.3)
            self.shot("verified")
            self.click(406, 294)  # Intentionally keep A's divergent edit local.
            self.key("Escape")
        # Both devices now hold a different, unsubmitted edit of the same note.
        self.select("b")
        with self.open():
            self.key("ctrl+End", "c")
            self.expect("peer-edit", ["from Abc"])
            self.key("ctrl+shift+s")
            sleep(0.25)
            self.upload("peer-published", 250)
        self.select("a")
        with self.open():
            sleep(1.1)
            self.expect("conflict-never-overwrites", ["from Aba"])
            self.key("ctrl+shift+s")
            sleep(0.4)
            self.click(400, 250)  # Explicit comparison after opting out.
            sleep(1.3)
            self.shot("conflict")
            self.click(420, 383)
            self.shot("conflict-confirm")
            self.expect("before-confirm", ["from Aba"])
            self.click(420, 325)
            self.wait(
                "conflict-preserved",
                lambda: sorted(r[2] for r in self.rows()) == ["from Aba", "from Abc"],
            )
            sleep(0.5)
            self.shot("merged")
            self.click(495, 250)
            self.wait(
                "local-signout",
                lambda: not self.token.exists() and other_token.exists(),
            )
            self.shot("signed-out")
            self.key("Escape")
        require(len(self.bundles()) == 4, "logout or conflict changed the remote")
        recovered = self.root / "recovered"
        self.run(self.binary, "restore-bundle", initial, recovered)
        self.wait(
            "active-vault-untouched",
            lambda: sorted(r[2] for r in self.rows()) == ["from Aba", "from Abc"],
        )
        self.wait(
            "no-duplicate-asset",
            lambda: len(list(self.remote.glob("Sanxiu/*.object"))) == 5,
        )
        self.wait(
            "restored-attachment", lambda: (recovered / attachment).read_bytes() == data
        )
        self.db = recovered / "library.sqlite"
        self.expect("recovered-previous-snapshot", ["from A"])
        require(
            all(b"fake-refresh-token" not in p.read_bytes() for p in self.bundles()),
            "token in remote",
        )


if __name__ == "__main__":
    raise SystemExit(main(DriveCase, ("drive",)))
