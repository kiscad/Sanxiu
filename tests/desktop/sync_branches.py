#!/usr/bin/env python3
"""Three isolated profiles sharing a forked test remote and private save portal."""

import hashlib
import shutil
import sys
from time import sleep

from drive import RCLONE, DriveCase
from x11 import main, process, require

# Only the case's private session bus receives this provider. The chosen file
# is always under the temporary test directory, outside every local vault.
PORTAL = r"""
from pathlib import Path
import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus()
name = dbus.service.BusName('org.freedesktop.portal.Desktop', bus, do_not_queue=True)
root = '/org/freedesktop/portal/desktop'

class Response(dbus.service.Object):
    @dbus.service.signal('org.freedesktop.portal.Request',signature='ua{sv}')
    def Response(self, code, values):
        pass

class Picker(dbus.service.Object):
    @dbus.service.method('org.freedesktop.DBus.Properties',in_signature='ss',out_signature='v')
    def Get(self, iface, prop):
        return dbus.UInt32(4)
    @dbus.service.method('org.freedesktop.portal.FileChooser',in_signature='ssa{sv}',out_signature='o',sender_keyword='sender')
    def SaveFile(self, parent, title, config, sender=None):
        path = root + '/request/' + sender[1:].replace('.', '_') + '/' + config['handle_token']
        claim = Response(bus, path)
        def selected():
            file = Path.cwd().joinpath('branch.bundle')
            claim.Response(0, {'uris': dbus.Array([file.as_uri()], signature='s')})
            return False
        GLib.timeout_add(100, selected)
        return dbus.ObjectPath(path)

picker = Picker(bus, root)
Path('ready').touch()
GLib.MainLoop().run()
"""


class BranchCase(DriveCase):
    def branches(self):
        with process([sys.executable, "-c", PORTAL], self.env, self.root) as portal:
            self.wait("save-portal", lambda: (self.root / "ready").exists())
            self.exercise(portal)

    def exercise(self, portal):
        self.peers = {}
        self.remote = self.root / "remote"
        self.remote.mkdir()
        tool = self.root / "bin/rclone"
        tool.parent.mkdir()
        tool.write_text(RCLONE)
        tool.chmod(0o700)
        self.select("a")
        self.seed("origin")
        with self.open():
            self.connect("a")
            self.click(944, 295)
            self.upload("created", 325)
        folder = self.remote / "Sanxiu"
        root = self.root / "base"
        shutil.copytree(folder, root)
        for name in ("b", "c"):
            self.select(name)
            self.seed("scratch")
            with self.open():
                self.connect(name)
                self.click(944, 335)
                self.click(438, 351)
                self.expect("joined-" + name, ["origin"])
                sleep(0.4)
                self.key("Escape")
        # Isolate the three concurrent publications until each is complete.
        for name in ("a", "b", "c"):
            self.select(name)
            with self.open():
                self.key("ctrl+End", name)
                self.expect("draft-" + name, ["origin" + name])
                self.key("ctrl+shift+s")
                sleep(0.3)
                self.upload("published-" + name, 250)
            folder.rename(self.root / ("fork-" + name))
            shutil.copytree(root, folder)
        for name in ("a", "b", "c"):
            for file in (self.root / ("fork-" + name)).iterdir():
                if not (folder / file.name).exists():
                    shutil.copy2(file, folder)
        require(len(self.bundles()) == 4, "expected 3 heads and a shared root")
        ordered = sorted(
            (hashlib.sha256(p.name.encode()).hexdigest(), name)
            for name in ("a", "b", "c")
            for p in (self.root / ("fork-" + name)).glob("*.bundle")
            if not (root / p.name).exists()
        )
        output = self.root / "branch.bundle"
        self.select("a")
        with self.open():
            sleep(1.5)
            self.key("ctrl+shift+s")
            sleep(0.5)
            self.shot("heads")
            self.click(421, 418)
            sleep(1.0)
            self.shot("preview")
            self.click(530, 418)
            self.wait("saved-independent-bundle", output.exists)
            self.shot("exported")
            self.expect("conflict-never-overwrites", ["origina"])
            require(len(self.bundles()) == 4, "branch export changed remote history")
            require(portal.poll() is None, "private portal exited")
            self.click(635, 563)  # Choose a different branch.
            self.shot("pending")
            self.click(436, 351)
            self.wait("all-parents-recorded", lambda: len(self.bundles()) == 6)
            self.expect("selected-branch", ["origin" + ordered[1][1]])
            self.shot("applied")
            self.key("Escape")
        folder.rename(self.root / "disconnected")
        target = self.root / "restored"
        self.run(self.binary, "restore-bundle", output, target)
        self.db = target / "library.sqlite"
        self.expect("independent-recovery", ["origin" + ordered[0][1]])


if __name__ == "__main__":
    raise SystemExit(main(BranchCase, ("branches",)))
