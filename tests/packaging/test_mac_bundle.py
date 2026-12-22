"""Exercise layout and failure paths. Mocked Apple tools are not Mac evidence."""

import os
import plistlib
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/writer/packaging"))
import mac_bundle
from test_candidate import make_report

TARGET = "aarch64-apple-darwin"


class BundleTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.apps = self.root / "Applications"
        self.src = self.root / "candidate"
        self.meta = make_report(self.src, target=TARGET)
        self.enter(patch.dict(os.environ, {"HOME": str(self.root)}))
        self.enter(patch.object(mac_bundle, "native_target", return_value=TARGET))

    def enter(self, ctx):
        value = ctx.start()
        self.addCleanup(ctx.stop)
        return value

    def tools(self, *args, **kwargs):
        cmd = args[0]
        if cmd == "/usr/bin/sips":
            self.assertTrue(args[4].is_absolute())
            self.assertTrue(args[4].is_file())
            args[-1].write_bytes(b"img")
        elif cmd == "/usr/bin/iconutil":
            self.assertEqual(len(list(args[-1].glob("*.png"))), 10)
            args[4].write_bytes(b"icon")
        elif cmd == "/usr/bin/plutil":
            return plistlib.loads(args[-1].read_bytes())
        elif cmd == "/usr/bin/codesign":
            if "--sign" in args:
                (args[-1] / mac_bundle.EXEC).write_bytes(b"signed local binary")
            else:
                self.assertIn("--verify", args)
        elif args[1] == "--version":
            self.assertNotIn("SANXIU_PROFILE", kwargs["env"])
            self.assertNotIn("WRITER_DATA_DIR", kwargs["env"])
            self.assertTrue(os.access(cmd, os.X_OK))
            return self.meta["version_text"]
        elif args[1] == "doctor":
            return "OK"
        else:
            self.fail("Unrecognized command")

    def test_daily_and_dev_bundles_and_matching_cli_links_can_coexist(self):
        self.enter(patch.object(mac_bundle, "run", side_effect=self.tools))
        for profile, name, suffix, command in [
            ("daily", "Sanxiu", "", "writer"),
            ("dev", "Sanxiu Dev", ".Dev", "writer-dev"),
        ]:
            if profile == "dev":
                self.src = self.root / "dev"
                self.meta = make_report(self.src, target=TARGET, profile=profile)
            result = mac_bundle.package(
                Path(os.path.relpath(self.src.resolve())), self.apps, link_cli=True
            )
            app = self.apps / (name + ".app")
            info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
            self.assertEqual(
                info["CFBundleIdentifier"], "io.github.kiscad.Sanxiu" + suffix
            )
            self.assertEqual(info["CFBundleExecutable"], "writer")
            self.assertEqual(info["CFBundleName"], name)
            self.assertEqual(info["SanxiuSource"], self.meta["source"])
            self.assertEqual((app / mac_bundle.ICON).read_bytes(), b"icon")
            cli = self.root / ".local/bin" / command
            self.assertEqual(cli.readlink(), app / mac_bundle.EXEC)
            self.assertEqual(result["signed_writer_sha256"], mac_bundle.digest(cli))
            self.assertNotEqual(result["writer_sha256"], result["signed_writer_sha256"])
            self.assertEqual((self.src / "writer").read_text(), "writer")
            with self.assertRaisesRegex(ValueError, "already exists"):
                mac_bundle.package(self.src, self.apps)
            self.assertEqual(cli.read_bytes(), b"signed local binary")

    def test_wrong_host_and_failed_validation_never_publish(self):
        with patch.object(
            mac_bundle, "native_target", return_value="x86_64-apple-darwin"
        ), self.assertRaisesRegex(ValueError, "architecture"):
            mac_bundle.package(self.src, self.apps, True)
        with patch.object(mac_bundle, "run", side_effect=self.tools):
            self.meta["version_text"] = "wrong compiler"
            with self.assertRaisesRegex(ValueError, "does not match"):
                mac_bundle.package(self.src, self.apps, True)
        self.assertEqual(list(self.apps.iterdir()), [])
        self.assertFalse((self.root / ".local").exists())
        (self.src / "writer").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "checksum"):
            mac_bundle.package(self.src, self.apps)

    def test_unrelated_cli_paths_and_dangling_links_are_preserved(self):
        link = self.root / ".local/bin/writer"
        link.parent.mkdir(parents=True)
        link.symlink_to(self.root / "missing")
        with self.assertRaisesRegex(ValueError, "Existing CLI"):
            mac_bundle.package(self.src, self.apps, True)
        self.assertEqual(link.readlink(), self.root / "missing")
        self.assertFalse(self.apps.exists())


if __name__ == "__main__":
    unittest.main()
