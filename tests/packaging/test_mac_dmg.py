"""Exercise DMG staging and publication without requiring Apple tools."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/sanxiu/packaging"))
import mac_dmg


class DiskImageTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.output = self.root / "Sanxiu.dmg"
        self.candidate = self.root / "candidate"
        bundle = patch.object(mac_dmg, "package", side_effect=self.package)
        self.package_mock = bundle.start()
        self.addCleanup(bundle.stop)
        tool = patch.object(mac_dmg, "run", side_effect=self.tool)
        self.run_tool = tool.start()
        self.addCleanup(tool.stop)

    def package(self, source, contents):
        self.assertEqual(source, self.candidate)
        app = contents / "Sanxiu Dev.app"
        app.mkdir(parents=True)
        return {
            "app": str(app),
            "target": "aarch64-apple-darwin",
            "commit": "abc",
            "signed_sanxiu_sha256": "123",
        }

    def tool(self, command, *args, **kwargs):
        self.assertFalse(self.output.exists())
        if args[-1] == "--help":
            self.assertEqual(
                (command, *args),
                (mac_dmg.DISKUTIL, "image", "create", "from", "--help"),
            )
            return "Usage: diskutil image create from [--volumeName <name>] [--format <format>]"
        if args[0] == "verify":
            self.assertEqual(command, mac_dmg.HDIUTIL)
            self.assertEqual(args[1].read_bytes(), b"image")
            return

        image = args[-1]
        if command == mac_dmg.DISKUTIL:
            self.assertEqual(args[:3], ("image", "create", "from"))
            contents = args[-2]
            name_flag, format_flag = "--volumeName", "--format"
        else:
            self.assertEqual(command, mac_dmg.HDIUTIL)
            self.assertEqual(args[0], "create")
            contents = args[args.index("-srcfolder") + 1]
            self.assertEqual(args[args.index("-fs") + 1], "HFS+")
            name_flag, format_flag = "-volname", "-format"
        self.assertEqual(args[args.index(name_flag) + 1], "Sanxiu Dev")
        self.assertEqual(args[args.index(format_flag) + 1], "UDZO")
        self.assertEqual(
            sorted(p.name for p in contents.iterdir()),
            ["Applications", "Sanxiu Dev.app"],
        )
        self.assertEqual((contents / "Applications").readlink(), Path("/Applications"))
        image.write_bytes(b"image")

    def test_verify_before_publishing_and_refuse_overwrite(self):
        report = mac_dmg.create_dmg(self.candidate, self.output)
        self.assertEqual(self.run_tool.call_count, 3)
        self.assertEqual(report["sha256"], mac_dmg.digest(self.output))
        with self.assertRaisesRegex(ValueError, "already exists"):
            mac_dmg.create_dmg(self.candidate, self.output)
        self.assertEqual(self.output.read_bytes(), b"image")

    def test_verification_failure_leaves_no_image(self):
        def fail_verify(command, *args, **kwargs):
            self.tool(command, *args, **kwargs)
            if args[0] == "verify":
                raise subprocess.CalledProcessError(1, "verify")

        self.run_tool.side_effect = fail_verify
        with self.assertRaises(subprocess.CalledProcessError):
            mac_dmg.create_dmg(self.candidate, self.output)
        self.assertEqual(list(self.root.iterdir()), [])

    def test_older_mac_uses_hdiutil_when_diskutil_lacks_image_creation(self):
        def older_mac(command, *args, **kwargs):
            if command == mac_dmg.DISKUTIL:
                self.assertEqual(args[-1], "--help")
                raise subprocess.CalledProcessError(1, command)
            return self.tool(command, *args, **kwargs)

        self.run_tool.side_effect = older_mac
        mac_dmg.create_dmg(self.candidate, self.output)
        self.assertEqual(self.output.read_bytes(), b"image")

    def test_creation_error_does_not_retry_or_publish_partial_image(self):
        def fail_create(command, *args, **kwargs):
            out = self.tool(command, *args, **kwargs)
            if args[-1] != "--help":
                self.assertEqual(command, mac_dmg.DISKUTIL)
                raise subprocess.CalledProcessError(1, command)
            return out

        self.run_tool.side_effect = fail_create
        with self.assertRaises(subprocess.CalledProcessError):
            mac_dmg.create_dmg(self.candidate, self.output)
        self.assertEqual(list(self.root.iterdir()), [])

    def test_concurrent_output_survives_publication(self):
        def concurrent_output(command, *args, **kwargs):
            out = self.tool(command, *args, **kwargs)
            if args[0] == "verify":
                self.output.write_bytes(b"other build")
            return out

        self.run_tool.side_effect = concurrent_output
        with self.assertRaises(FileExistsError):
            mac_dmg.create_dmg(self.candidate, self.output)
        self.assertEqual(self.output.read_bytes(), b"other build")
        self.assertEqual(list(self.root.iterdir()), [self.output])

    def test_reuses_existing_app_bundle_without_rebundling(self):
        self.candidate.mkdir()
        (self.candidate / "release.json").write_text(
            '{"target": "aarch64-apple-darwin", "commit": "abc"}'
        )
        app = self.root / "Sanxiu Dev.app"
        binary = app / "Contents/MacOS/sanxiu"
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"signed-binary")
        report = mac_dmg.create_dmg(self.candidate, self.output, app_bundle=app)
        self.package_mock.assert_not_called()
        self.assertEqual(report["signed_sanxiu_sha256"], mac_dmg.digest(binary))
        self.assertEqual(report["sha256"], mac_dmg.digest(self.output))


if __name__ == "__main__":
    unittest.main()
