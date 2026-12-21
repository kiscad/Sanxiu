"""Validate the Mac evidence gate without building or claiming a native Mac run."""

import contextlib
import ctypes
import errno
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/writer/packaging"))
import mac_check

ARM = "aarch64-apple-darwin"
INTEL = "x86_64-apple-darwin"


def transcript(names):
    return "\n".join(
        [
            f"running {len(names)} tests",
            *(f"test {name} ... ok" for name in names),
            (
                f"test result: ok. {len(names)} passed; 0 failed; 0 ignored; "
                "0 measured; 0 filtered out; finished in 0.01s"
            ),
        ]
    )


class MacCheckTests(unittest.TestCase):
    def probe(self, value=0, error=None, size=None):
        def sysctl(key, out, count, value_in, length):
            self.assertEqual(key, b"sysctl.proc_translated")
            self.assertEqual((value_in, length), (None, 0))
            if error:
                return -1
            ctypes.cast(out, ctypes.POINTER(ctypes.c_int))[0] = value
            if size is not None:
                ctypes.cast(count, ctypes.POINTER(ctypes.c_size_t))[0] = size
            return 0

        lib = SimpleNamespace(sysctlbyname=sysctl)
        with (
            patch.object(mac_check.platform, "system", return_value="Darwin"),
            patch.object(mac_check.platform, "machine", return_value="x86_64"),
            patch.object(ctypes, "CDLL", return_value=lib) as load,
            patch.object(ctypes, "get_errno", return_value=error),
        ):
            target = mac_check.native_target()
            load.assert_called_once_with(None, use_errno=True)
            return target

    def test_rosetta_is_queried_in_process_and_only_missing_oid_is_native(self):
        self.assertEqual(self.probe(), INTEL)
        self.assertEqual(self.probe(error=errno.ENOENT), INTEL)
        with self.assertRaisesRegex(ValueError, "Rosetta"):
            self.probe(1)
        with self.assertRaisesRegex(OSError, "Rosetta"):
            self.probe(error=errno.EPERM)
        for kwargs in ({"value": -1}, {"value": 2}, {"size": 1}):
            with self.subTest(**kwargs), self.assertRaisesRegex(ValueError, "Rosetta"):
                self.probe(**kwargs)

    def test_cross_target_compiler_cargo_and_environment_are_rejected(self):
        with (
            patch.object(mac_check, "native_target", return_value=ARM),
            patch.object(mac_check, "run") as run,
            patch.dict(os.environ, {"CARGO_BUILD_TARGET": ARM}),
        ):
            for tool in ("rustc", "cargo"):
                run.side_effect = lambda name, _, wrong=tool: (
                    "host: " + (INTEL if name == wrong else ARM)
                )
                with self.subTest(tool=tool), self.assertRaisesRegex(ValueError, tool):
                    mac_check.native_host()
            run.side_effect = None
            run.return_value = f"host: {ARM}"
            self.assertEqual(mac_check.native_host(), ARM)
            os.environ["CARGO_BUILD_TARGET"] = INTEL
            with self.assertRaisesRegex(ValueError, "CARGO_BUILD_TARGET"):
                mac_check.native_host()

    def test_positive_aggregate_cannot_mask_an_absent_or_ignored_required_case(self):
        for group, cases in mac_check.REQUIRED_TESTS.items():
            full = transcript(cases) + "\n" + transcript([])
            self.assertEqual(mac_check.passed_tests(group, full), len(cases))
            for invalid in (
                transcript(cases).splitlines()[-1],
                full + "\ntest result: FAILED. 0 passed; 1 failed",
                full + "\ntest unmatched ... ok",
            ):
                with self.assertRaisesRegex(ValueError, "Incomplete"):
                    mac_check.passed_tests(group, invalid)
            for missing in cases:
                others = [case for case in cases if case != missing]
                text = (
                    transcript([*others, "unrelated"]) + f"\ntest {missing} ... ignored"
                )
                with (
                    self.subTest(case=missing),
                    self.assertRaisesRegex(ValueError, missing),
                ):
                    mac_check.passed_tests(group, text)
        # Two successful Linux profile tests lack the macOS-only Finder test.
        self.assertIn(
            "finder_and_cli_use_native_paths_without_xdg_and_keep_old_daily_vaults",
            mac_check.REQUIRED_TESTS["app"],
        )

    def test_native_tests_pin_the_target_and_candidate_must_match_before_reporting(
        self,
    ):
        groups = iter(mac_check.REQUIRED_TESTS.items())
        seen = []

        def tools(*cmd, **kwargs):
            if cmd[:2] == ("cargo", "test"):
                self.assertEqual(cmd[cmd.index("--target") + 1], ARM)
                self.assertIn("--offline", cmd)
                self.assertIn("--locked", cmd)
                self.assertEqual(cmd[-3:], ("--", "--format=pretty", "--color=never"))
                self.assertTrue(Path(kwargs["env"]["WRITER_DATA_DIR"]).parent.is_dir())
                group, cases = next(groups)
                seen.append(group)
                return transcript(cases)
            return "test tool"

        meta = {
            "commit": "a",
            "target": INTEL,
            "writer_sha256": "digest",
            "build": "id",
            "source": "source",
        }
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.object(mac_check, "native_host", return_value=ARM),
            patch.object(mac_check, "clean_commit", return_value="a"),
            patch.object(mac_check, "inspect", return_value={"runtime_shaders": True}),
            patch.object(mac_check, "run", side_effect=tools),
            patch.object(mac_check, "build", return_value=meta),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            args = SimpleNamespace(output=Path(tmp), offline=True, jobs=3)
            report = args.output / "mac-check.json"
            with self.assertRaisesRegex(ValueError, "architecture"):
                mac_check.native_check(args)
            self.assertFalse(report.exists())
            self.assertEqual(seen, ["core_store", "fonts", "app"])
            meta["target"] = ARM
            groups = iter(mac_check.REQUIRED_TESTS.items())
            mac_check.native_check(args)
            evidence = json.loads(report.read_text())
            self.assertEqual(evidence["target"], ARM)
            for group, cases in mac_check.REQUIRED_TESTS.items():
                self.assertEqual(evidence[group + "_tests_passed"], len(cases))
                self.assertEqual(evidence["required_tests_passed"][group], list(cases))


if __name__ == "__main__":
    unittest.main()
