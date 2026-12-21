"""Run only under a disposable HOME. Exercise the CLI, desktop links and rollback."""

import json
import os
import platform
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
from test_candidate import candidate, checksums, make_report

PACKAGING = Path(__file__).resolve().parents[2] / "apps/writer/packaging"


def mock_candidate(folder, version, profile="daily"):
    report = make_report(
        folder, target=f"{platform.machine()}-unknown-linux-gnu", profile=profile
    )
    for name in candidate.LAUNCHERS:
        (folder / name).write_bytes((PACKAGING / name).read_bytes())
    report["build"] = version * 20
    report["version_text"] = report["version_text"].replace("b" * 20, report["build"])
    binary = folder / "writer"
    binary.write_text("#!/bin/sh\ncat <<'END'\n" + report["version_text"] + "\nEND\n")
    binary.chmod(0o755)
    report["writer_sha256"] = candidate.digest(binary)
    (folder / "release.json").write_text(json.dumps(report))
    checksums(folder)


def kill_at_switch(test, module, when, *args):
    script = """
import importlib, os, sys
installer = importlib.import_module(sys.argv.pop(1))

when = sys.argv.pop(1)
replace = os.replace
def interrupt(source, dest):
    if dest.name != "current":
        return replace(source, dest)
    if when == "after":
        replace(source, dest)
    os._exit(81)
os.replace = interrupt
installer.main()
"""
    result = subprocess.run(
        [sys.executable, "-B", "-c", script, module, when, *args],
        cwd=PACKAGING,
        check=False,
        env={**test.env, "TMPDIR": str(test.root)},
        capture_output=True,
    )
    test.assertEqual(result.returncode, 81, result)


@unittest.skipUnless(platform.system() == "Linux", "Linux desktop")
class LinuxTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.home = self.root / "test user"
        self.bin = self.home / ".local/bin/writer"
        self.data = self.root / "data"
        self.sentinel = self.data / "ulysses-rust" / "sentinel"
        self.sentinel.parent.mkdir(parents=True)
        self.sentinel.write_text("keep")
        self.launcher = self.data / "applications/io.github.kiscad.Sanxiu.desktop"
        self.env = {
            "HOME": str(self.home),
            "PATH": f"{self.bin.parent}:/usr/bin:/bin",
            "XDG_DATA_HOME": str(self.data),
        }
        self.a = self.root / "one"
        self.b = self.root / "two"
        mock_candidate(self.a, "a")
        mock_candidate(self.b, "b")

    def linux(self, *args, fail=False):
        out = subprocess.run(
            [sys.executable, "-B", PACKAGING / "linux.py", *args],
            cwd=self.root,
            check=False,
            env=self.env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(out.returncode != 0, fail, out)
        self.assertEqual(self.sentinel.read_text(), "keep")
        return out

    def test_install_upgrade_repeat_rollback_uninstall_and_profile_isolation(self):
        self.linux("install", self.a)
        self.assertIn(f'Exec="{self.bin}"', self.launcher.read_text())
        self.assertIn("a" * 20, self.linux("check").stdout)
        self.linux("rollback", fail=True)
        dev = self.root / "dev"
        mock_candidate(dev, "c", "dev")
        self.linux("install", dev)
        self.linux("install", self.b)
        self.linux("install", self.b)
        self.assertIn("b" * 20, self.linux("check").stdout)
        self.linux("rollback")
        self.assertIn("a" * 20, self.linux("check").stdout)
        self.linux("uninstall")
        self.assertFalse(os.path.lexists(self.bin))
        self.assertFalse(os.path.lexists(self.launcher))
        self.assertIn("c" * 20, self.linux("check", "--profile", "dev").stdout)
        self.linux("uninstall", "--profile", "dev")

    def test_unmanaged_entries_and_corruption_leave_current_version_untouched(self):
        self.bin.parent.mkdir(parents=True)
        self.bin.write_text("unmanaged")
        self.linux("install", self.a, fail=True)
        self.assertEqual(self.bin.read_text(), "unmanaged")
        self.bin.unlink()
        self.linux("install", self.a)
        (self.b / "writer").write_text("damaged")
        self.linux("install", self.b, fail=True)
        self.assertIn("a" * 20, self.linux("check").stdout)
        self.launcher.unlink()
        self.launcher.write_text("other")
        self.linux("uninstall", fail=True)
        self.assertEqual(self.launcher.read_text(), "other")
        self.assertTrue(self.bin.is_file())

    def test_interruption_either_side_of_current_switch_preserves_rollback(self):
        self.linux("install", self.a)
        kill_at_switch(self, "linux", "before", "install", self.b)
        self.linux("rollback", fail=True)
        self.assertIn("a" * 20, self.linux("check").stdout)
        self.linux("install", self.b)
        kill_at_switch(self, "linux", "before", "rollback")
        self.assertEqual(self.bin.read_bytes(), (self.b / "writer").read_bytes())
        self.linux("rollback")
        self.assertIn("a" * 20, self.linux("check").stdout)
        kill_at_switch(self, "linux", "after", "rollback")
        self.assertIn("b" * 20, self.linux("check").stdout)
        self.linux("rollback")
        self.assertIn("a" * 20, self.linux("check").stdout)

    def test_check_highlights_path_shadowing(self):
        self.linux("install", self.a)
        self.env["PATH"] = "/usr/bin:/bin"
        self.assertIn("PATH", self.linux("check", fail=True).stderr)


if __name__ == "__main__":
    unittest.main()
