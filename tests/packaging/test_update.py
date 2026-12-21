"""Offline upgrade transactions under a disposable HOME, with real OpenSSH keys."""

import os
import shutil
import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/writer/packaging"))
import linux
import mac_bundle
import release
import update
from test_linux import kill_at_switch, mock_candidate
from test_release import ReleaseFixture


class UpdateTests(ReleaseFixture):
    def setUp(self):
        super().setUp()
        self.b = self.root / "next"
        self.next = self.root / "next.zip"
        mock_candidate(self.b, "b")
        self.sign(self.b, self.next, 2)
        self.bin = self.home / ".local/bin/writer"
        self.env["PATH"] = f"{self.bin.parent}:/usr/bin:/bin"
        self.note = self.home / ".local/share/ulysses-rust/sentinel"
        self.note.parent.mkdir(parents=True)
        self.note.write_text("本地笔记")

    def update(self, package, rollback=False, fail=False, public=None):
        result = self.cli(
            "rollback" if rollback else "apply",
            package,
            "--trusted-key",
            public or self.pub,
            "--channel",
            "stable",
            fail=fail,
        )
        self.assertEqual(self.note.read_text(), "本地笔记")
        return result

    def unmanaged(self, *args, fail=True):
        result = subprocess.run(
            [sys.executable, "-B", linux.__file__, *args],
            check=False,
            env=self.env,
            cwd=self.root,
            capture_output=True,
        )
        self.assertEqual(bool(result.returncode), fail, result)

    def test_truncated_transfer_key_switch_corruption_and_rollback(self):
        self.update(self.package)
        first = self.bin.read_bytes()
        bad = self.root / "incomplete.zip"
        bad.write_bytes(self.next.read_bytes()[:-100])
        self.update(bad, fail=True)
        self.assertEqual(self.bin.read_bytes(), first)
        # A package and its attacker's key cannot silently replace the pin.
        wrong = self.root / "another-key"
        self.generate(wrong)
        with patch.object(self, "key", wrong):
            self.sign(self.b, self.root / "other.zip", 2)
        self.update(
            self.root / "other.zip", public=Path(str(wrong) + ".pub"), fail=True
        )
        self.assertEqual(self.bin.read_bytes(), first)
        self.update(self.next)
        second = self.bin.read_bytes()
        self.assertNotEqual(first, second)
        self.unmanaged("install", self.source)
        self.unmanaged("rollback")
        self.update(self.package, fail=True)
        self.update(self.next, rollback=True, fail=True)
        self.update(bad, rollback=True, fail=True)
        self.assertEqual(self.bin.read_bytes(), second)
        self.update(self.package, rollback=True)
        self.assertEqual(self.bin.read_bytes(), first)
        self.update(self.next)
        self.assertEqual(self.bin.read_bytes(), second)
        self.update(self.next)
        previous = self.bin.readlink().parent.with_name("previous")
        (previous / "sanxiu.svg").write_bytes(b"corrupt")
        self.update(self.package, rollback=True, fail=True)
        self.assertEqual(self.bin.read_bytes(), second)

    def test_signed_rollback_can_retry_after_process_exit_before_switch(self):
        self.update(self.package)
        first = self.bin.read_bytes()
        self.update(self.next)
        second = self.bin.read_bytes()
        kill_at_switch(
            self,
            "release",
            "before",
            "rollback",
            self.package,
            "--trusted-key",
            self.pub,
            "--channel",
            "stable",
        )
        self.assertEqual(self.bin.read_bytes(), second)
        self.update(self.package, rollback=True)
        self.assertEqual(self.bin.read_bytes(), first)
        self.update(self.next)
        self.assertEqual(self.bin.read_bytes(), second)

    def test_enrollment_and_package_manager_boundaries(self):
        # Refuse to shadow a command managed elsewhere, even on the first install.
        other = self.root / "other/bin"
        other.mkdir(parents=True)
        command = other / "writer"
        command.write_bytes(b"managed")
        command.chmod(0o755)
        with patch.dict(self.env, {"PATH": f"{other}:/usr/bin:/bin"}):
            self.update(self.package, fail=True)
        self.assertEqual(command.read_bytes(), b"managed")
        self.assertFalse(os.path.lexists(self.bin))
        self.unmanaged("install", self.source, fail=False)
        self.update(self.next, fail=True)
        self.update(self.package)
        self.update(self.next)
        self.assertEqual(self.bin.read_bytes(), (self.b / "writer").read_bytes())
        self.unmanaged("uninstall", fail=False)
        self.assertFalse(os.path.lexists(self.bin))
        self.update(self.package, fail=True)
        self.update(self.next)

    def test_simulated_mac_switch_uses_the_same_verified_version_for_cli_and_finder(
        self,
    ):
        def package(src, stage):
            binary = stage / "Sanxiu.app" / mac_bundle.EXEC
            binary.parent.mkdir(parents=True)
            shutil.copyfile(src / "writer", binary)

        with (
            patch.dict(os.environ, self.env, clear=True),
            patch.object(update.platform, "system", return_value="Darwin"),
            patch.object(update, "run", return_value=""),
            patch.object(mac_bundle, "package", side_effect=package),
        ):
            app = self.home / "Applications/Sanxiu.app" / mac_bundle.EXEC
            for source, seq, rollback in (
                (self.source, 1, False),
                (self.b, 2, False),
                (self.source, 1, True),
            ):
                meta = release.verify(source)
                update.install(
                    source, meta, release.signing_key(self.pub), seq, rollback
                )
                self.assertTrue(os.path.samefile(app, self.bin))
                self.assertEqual(
                    self.bin.read_bytes(), (source / "writer").read_bytes()
                )


if __name__ == "__main__":
    unittest.main()
