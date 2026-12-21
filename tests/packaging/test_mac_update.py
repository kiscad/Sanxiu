"""Real OpenSSH packages and file switches with simulated Mac tools and writer."""

import contextlib
import io
import json
import os
import plistlib
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/writer/packaging"))
import mac_bundle
import mac_check
import release
import update
from test_candidate import candidate, checksums, make_report

TARGET = "aarch64-apple-darwin"


class MacUpdateTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        home = self.root / "mac user"
        home.mkdir()
        self.bin = home / ".local/bin/writer"
        self.app = home / "Applications/Sanxiu.app"
        self.note = home / "Library/Application Support/Sanxiu/Vault/sentinel"
        self.note.parent.mkdir(parents=True)
        self.note.write_text("本地笔记")
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        env = {"HOME": str(home), "PATH": f"{self.bin.parent}:/usr/bin:/bin"}
        stack.enter_context(patch.dict(os.environ, env, clear=True))
        stack.enter_context(
            patch.object(update.platform, "system", return_value="Darwin")
        )
        for module in (mac_bundle, mac_check):
            stack.enter_context(
                patch.object(module, "native_target", return_value=TARGET)
            )
        for module in (mac_bundle, update):
            stack.enter_context(patch.object(module, "run", side_effect=self.apple))
        self.manager = update.MacInstaller("daily")
        self.key = self.root / "key"
        subprocess.run(
            [release.KEYGEN, "-q", "-t", "ed25519", "-N", "", "-f", self.key],
            check=True,
        )
        self.first = self.sign("a", 1)
        self.second = self.sign("b", 2)

    def sign(self, tag, sequence):
        source = self.root / tag
        meta = make_report(source, target=TARGET, source=tag)
        binary = source / "writer"
        binary.write_text(meta["version_text"])
        meta["writer_sha256"] = candidate.digest(binary)
        (source / "release.json").write_text(json.dumps(meta))
        checksums(source)
        package = self.root / (tag + ".zip")
        release.sign(source, package, self.key, "stable", sequence)
        return package

    def apple(self, program, *args, **kwargs):
        if program in ("/usr/bin/sips", "/usr/bin/iconutil"):
            dest = args[-1] if program.endswith("/sips") else args[-2]
            dest.write_bytes(b"image")
        elif program == "/usr/bin/plutil":
            plistlib.loads(args[-1].read_bytes())
        elif program == "/usr/bin/codesign":
            binary = args[-1] / mac_bundle.EXEC
            if "--sign" in args:
                binary.write_bytes(b"signed " + binary.read_bytes())
            else:
                self.assertIn("--verify", args)
                self.assertTrue(binary.read_bytes().startswith(b"signed "))
        else:
            self.assertIn(args, (("--version",), ("doctor",)))
            self.assertNotIn("WRITER_DATA_DIR", kwargs["env"])
            return program.read_text().removeprefix("signed ")

    def install(self, package, action="apply"):
        argv = [
            "release.py",
            action,
            str(package),
            "--channel",
            "stable",
            "--trusted-key",
            str(self.key) + ".pub",
        ]
        with patch.object(sys, "argv", argv), contextlib.redirect_stdout(io.StringIO()):
            release.main()

    def assert_active(self, package):
        binary = self.app / mac_bundle.EXEC
        self.assertTrue(os.path.samefile(binary, self.bin))
        self.assertTrue(os.access(binary, os.X_OK))
        source = self.root / package.stem
        self.assertEqual(
            binary.read_bytes(), b"signed " + (source / "writer").read_bytes()
        )
        self.assertEqual(self.note.read_text(), "本地笔记")

    def test_failed_switch_can_reverify_and_restore_exact_signed_bundle(self):
        self.install(self.first)
        self.assert_active(self.first)
        self.install(self.second)
        self.assert_active(self.second)
        replace = os.replace

        def fail_switch_and_cleanup(src, dest):
            if dest == self.manager.current or src == self.manager.saved_previous:
                raise OSError("simulated I/O failure")
            return replace(src, dest)

        with (
            patch.object(os, "replace", side_effect=fail_switch_and_cleanup),
            self.assertRaisesRegex(OSError, "simulated"),
        ):
            self.install(self.first, "rollback")
        self.assert_active(self.second)
        self.assertTrue(self.manager.saved_previous.is_symlink())
        bad = self.root / "bad.zip"
        with zipfile.ZipFile(self.first) as src, zipfile.ZipFile(bad, "x") as dest:
            for name in src.namelist():
                dest.writestr(
                    name, b"bad" if name == release.SIGNATURE else src.read(name)
                )
        with self.assertRaises(subprocess.CalledProcessError):
            self.install(bad, "rollback")
        self.assert_active(self.second)
        self.assertTrue(self.manager.saved_previous.is_symlink())
        with self.assertRaisesRegex(ValueError, "Stale release"):
            self.install(self.first)
        self.install(self.first, "rollback")
        self.assert_active(self.first)
        self.assertFalse(os.path.lexists(self.manager.saved_previous))
        self.install(self.second)
        self.assert_active(self.second)

    def test_archived_app_must_be_executable_and_match_signed_inventory(self):
        self.install(self.first)
        self.install(self.second)
        archive = self.manager.previous / self.app.name / mac_bundle.EXEC
        archive.chmod(0o644)
        with self.assertRaisesRegex(ValueError, "executable"):
            self.install(self.first, "rollback")
        self.assert_active(self.second)
        archive.chmod(0o755)
        archive.write_bytes(b"signed altered binary")
        with self.assertRaisesRegex(ValueError, "Archived version changed"):
            self.install(self.first, "rollback")
        self.assert_active(self.second)

    def test_existing_standalone_app_is_never_replaced(self):
        self.app.mkdir(parents=True)
        other = self.app / "other"
        other.write_bytes(b"standalone")
        with self.assertRaisesRegex(ValueError, "Unmanaged"):
            self.install(self.first)
        self.assertEqual(other.read_bytes(), b"standalone")
        self.assertFalse(os.path.lexists(self.bin))


if __name__ == "__main__":
    unittest.main()
