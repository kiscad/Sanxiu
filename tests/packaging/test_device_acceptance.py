"""Check report semantics using synthetic inputs, never a real user desktop."""

import json
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "desktop"))
import device_acceptance as device


def report(target, entry, scale=1):
    return {
        "format": 1,
        "target": target,
        "version": {"build": "test"},
        "entry": entry,
        "binary": "mocked",
        "display": {
            "backend": "Wayland" if target == "omarchy" else "AppKit",
            "displays": 2,
            "scale": scale,
        },
        "checks": {
            name: {"result": "pass", "evidence": "synthetic test"}
            for name in {**device.COMMON, **device.EXTRA[target]}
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
        for key, value in [("binary", "another"), ("version", {"build": "other"})]:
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

    def test_wayland_requires_separate_scale_records_and_real_compositor_evidence(self):
        linux = [
            report("omarchy", "terminal", 1.25),
            report("omarchy", "launcher", 1.5),
            report("omarchy", "launcher", 2),
        ]
        self.assertEqual(device.compare(linux), "omarchy")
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
