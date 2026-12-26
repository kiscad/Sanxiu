"""Check report semantics using synthetic inputs, never a real user desktop."""

import datetime
import itertools
import json
import plistlib
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/sanxiu/packaging"))
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "desktop"))
import device_acceptance as device

TIMES = itertools.count()


def report(target, entry, scale=1):
    mac = target == "mac"
    return {
        "format": 2,
        "target": target,
        "host": {
            "arch": "arm64" if mac else "x86_64",
            "system": "macos" if mac else "arch",
            "omarchy_version": None if mac else "3.8.5",
        },
        "session": "a" * 32,
        "launch": ("a" if entry == "terminal" else "b") * 32,
        "captured_at": datetime.datetime.fromtimestamp(next(TIMES))
        .astimezone()
        .isoformat(),
        "os": "test OS",
        "version": {
            "build": "3" * 20,
            "source": "4" * 64,
            "version": "0.1.0",
            "profile": "daily",
            "target": "aarch64-apple-darwin" if mac else "x86_64-unknown-linux-gnu",
            "compiler": "rustc test",
            "formats": "schema 1..=2 (write 2) · repository 2..=2",
        },
        "entry": entry,
        "binary": "5" * 64,
        "display": {
            "backend": "AppKit" if mac else "Wayland",
            "displays": 2,
            "scale": scale,
            "bundle_verified": mac,
        },
        "checks": {
            name: {"task": task, "result": "pass", "evidence": "synthetic test"}
            for name, task in {**device.COMMON, **device.EXTRA[target]}.items()
        },
    }


class DeviceTests(unittest.TestCase):
    def test_compositor_matches_pid_and_omits_titles_and_serials(self):
        monitors = [{"id": 1, "serial": "private", "scale": 1.5}]
        clients = [
            {
                "pid": 22,
                "mapped": True,
                "monitor": 1,
                "title": "private",
                "xwayland": False,
            }
        ]
        captured = device.hyprland(22, clients, monitors)
        self.assertEqual(captured["backend"], "Wayland")
        self.assertEqual(captured["scale"], 1.5)
        self.assertNotIn("private", json.dumps(captured))
        clients[0]["xwayland"] = True
        self.assertEqual(device.hyprland(22, clients, monitors)["backend"], "XWayland")
        with self.assertRaises(ValueError):
            device.hyprland(23, clients, monitors)
        with self.assertRaises(ValueError):
            device.hyprland(22, clients * 2, monitors)
        del clients[0]["xwayland"]
        with self.assertRaises(ValueError):
            device.hyprland(22, clients, monitors)

    def test_both_launches_need_matching_versions_and_evidence(self):
        first = report("mac", "terminal")
        second = report("mac", "finder")
        self.assertEqual(device.compare([first, second]), "mac")
        with self.assertRaises(ValueError):
            device.compare([first, first])
        for key, value in [
            ("binary", "b" * 64),
            ("version", dict(second["version"], build="c" * 20)),
        ]:
            with self.assertRaises(ValueError):
                device.compare([first, dict(second, **{key: value})])
        for key, value in [
            ("result", "pending"),
            ("result", "fail"),
            ("evidence", " "),
        ]:
            second = report("mac", "finder")
            second["checks"]["candidate"][key] = value
            with self.assertRaisesRegex(ValueError, "finder/candidate"):
                device.compare([first, second])

    def test_same_process_or_mixed_boot_cannot_count_as_distinct_launches(self):
        terminal = report("mac", "terminal")
        finder = report("mac", "finder")
        for key in ("launch", "captured_at"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                device.compare([terminal, dict(finder, **{key: terminal[key]})])
        with self.assertRaisesRegex(ValueError, "Mixed devices"):
            device.compare([terminal, dict(finder, session="c" * 32)])
        with self.assertRaisesRegex(ValueError, "both launch paths"):
            device.compare([terminal, dict(terminal, entry="finder")])

    def test_process_record_binds_the_directory_and_omits_pid_boot_and_path(self):
        with (
            tempfile.TemporaryDirectory() as temp,
            patch.object(device.sys, "platform", "darwin"),
            patch.object(device, "run", return_value="secret-boot-id"),
        ):
            root = Path(temp)
            pid = 4567891
            first = device.process_record(pid, root)
            self.assertEqual(device.process_record(pid, root), first)
            other = device.process_record(pid + 1, root)
            self.assertEqual(first["session"], other["session"])
            self.assertNotEqual(first["launch"], other["launch"])
            (root / "next").mkdir()
            self.assertNotEqual(
                first["session"], device.process_record(pid, root / "next")["session"]
            )
            for private in (str(pid), temp, "secret-boot-id"):
                self.assertNotIn(private, json.dumps(first))

    def test_native_checks_require_correct_platform_and_complete_bundle_evidence(self):
        for change in ("target", "bundle", "platform"):
            reports = [report("mac", "terminal"), report("mac", "finder")]
            for item in reports:
                if change == "target":
                    item["version"]["target"] = "aarch64-unknown-linux-gnu"
                elif change == "bundle":
                    item["display"].pop("bundle_verified")
                else:
                    item["host"]["system"] = "ubuntu"
            with self.subTest(change=change), self.assertRaises(ValueError):
                device.compare(reports)
        linux = [
            report("omarchy", "terminal", 1.25),
            report("omarchy", "launcher", 1.5),
            report("omarchy", "launcher", 2),
        ]
        for item in linux:
            item["host"]["omarchy_version"] = None
        with self.assertRaisesRegex(ValueError, "Omarchy"):
            device.compare(linux)

    def test_a_valid_signature_does_not_replace_the_app_build_check(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(device, "run") as run:
            writer = Path(temp) / "Sanxiu.app/Contents/MacOS/writer"
            writer.parent.mkdir(parents=True)
            info = writer.parents[1] / "Info.plist"
            meta = report("mac", "terminal")["version"]
            record = device.bundle_identity(meta)
            info.write_bytes(plistlib.dumps(record))
            device.verify_bundle(writer, meta)
            run.assert_called_once_with(
                "/usr/bin/codesign", "--verify", "--strict", writer.parents[2]
            )
            for key in ("SanxiuBuild", "SanxiuSource", "CFBundleIdentifier"):
                info.write_bytes(plistlib.dumps(dict(record, **{key: "unrelated"})))
                with (
                    self.subTest(key=key),
                    self.assertRaisesRegex(ValueError, "metadata"),
                ):
                    device.verify_bundle(writer, meta)

    def test_wayland_requires_separate_scale_records_and_real_compositor_evidence(self):
        linux = [
            report("omarchy", "terminal", 1.25),
            report("omarchy", "launcher", 1.5),
            report("omarchy", "launcher", 2),
        ]
        self.assertEqual(device.compare(linux), "omarchy")
        linux[0]["checks"]["150"]["result"] = "fail"
        with self.assertRaisesRegex(ValueError, "150"):
            device.compare(linux)
        linux[0]["checks"]["150"]["result"] = "pending"
        with self.assertRaisesRegex(ValueError, "200%"):
            device.compare(linux[:2])
        linux[1]["checks"]["150"]["result"] = "pending"
        with self.assertRaisesRegex(ValueError, "150"):
            device.compare(linux)
        linux[1]["display"]["backend"] = "XWayland"
        with self.assertRaisesRegex(ValueError, "XWayland"):
            device.compare(linux)


if __name__ == "__main__":
    unittest.main()
