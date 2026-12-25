"""Offline synthetic checks. Test data here is not evidence from physical devices."""

import copy
import hashlib
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import machine_trial as trial

CODE = "0123456789abcdef"
WRITER = os.getenv("SANXIU_TRIAL_WRITER")


def simulated():
    phases = {"upgrade": "dual", "rollback": "dual", "reapply": "dual", "restored": "archive"}
    for phase, roles in trial.ROLES.items():
        for role in roles:
            up = phase not in ("joined", "dual", "rollback")
            binary = {"A": "e", "B": "f", "C": "c", "D": "e"}[role] if up else role.lower()
            yield {
                "role": role,
                "phase": phase,
                "format": 2,
                "profile": "daily",
                "binary": binary * 64,
                "formats": "schema 1..=2 (write 2) · repository 1..=2",
                "omarchy_version": "3.8.5" if role == "B" else None,
                "launch": hashlib.sha256((phase + role).encode()).hexdigest()[:32]
                if phase != "restored"
                else None,
                "run": CODE,
                "mode": "release",
                "version": "0.1.0",
                "source": ("2" if up else "1") * 64,
                "build": binary * 20,
                "system": {"A": "ubuntu", "B": "arch", "C": "macos", "D": "ubuntu"}[role],
                "arch": "arm64" if role == "C" else "x86_64",
                "target": "aarch64-apple-darwin" if role == "C" else "x86_64-unknown-linux-gnu",
                "digest": hashlib.sha256(phases.get(phase, phase).encode()).hexdigest(),
                "vault_tag": role.lower() * 16,
                "allocated_bytes": 4000,
                "free_bytes": 10000,
                "counts": {
                    "sheets": 7,
                    "assets": 1,
                    "versions": 1,
                    "changes": 0,
                    "trash": 1,
                    "sheet_keywords": 1,
                },
                "verified_forks": 3 if phase == "restored" else 0,
            }


class CompareTests(unittest.TestCase):
    def setUp(self):
        self.reports = list(simulated())

    def test_cross_platform_matrix_and_complete_dual_subset(self):
        self.assertEqual(set(trial.compare(self.reports, "three")), set(trial.ROLES))
        self.assertEqual(len(trial.compare(self.reports[:10], "two")), 5)
        self.assertEqual(len(trial.compare(self.reports[::-1], "three")), 10)
        self.assertEqual(list(trial.compare(self.reports[:2])), ["joined"])

    def test_reapply_requires_the_same_upgrade_and_unchanged_notes_before_mac_joins(self):
        with self.assertRaisesRegex(ValueError, "reapply"):
            trial.compare(self.reports[:8], "two")
        for changed in (
            {"binary": "a" * 64},
            {"build": "a" * 20},
            {"digest": "9" * 64},
            {"launch": self.reports[4]["launch"]},
        ):
            reports = copy.deepcopy(self.reports[:10])
            for report in reports:
                if report["phase"] == "reapply":
                    report.update(changed)
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                trial.compare(reports, "two")

    def test_three_device_trial_and_offline_recovery_cannot_silently_use_the_old_build(self):
        for roles in ("ABC", "C", "D"):
            reports = copy.deepcopy(self.reports)
            for r in reports:
                if r["role"] in roles and r["phase"] in (
                    "turns",
                    "archive",
                    "moved",
                    "restored",
                    "continued",
                ):
                    key = "a" if r["role"] == "D" else r["role"].lower()
                    r.update(binary=key * 64, build=key * 20, source="1" * 64)
            with self.subTest(roles=roles), self.assertRaises(ValueError):
                trial.compare(reports, "three")

    def test_missing_duplicated_and_replayed_roles(self):
        bad = [[], self.reports[:-1], self.reports + self.reports[:1], self.reports[2:]]
        for reports in bad:
            with self.assertRaises(ValueError):
                trial.compare(reports, "three")
        for field, replacement in [
            ("run", "3" * 16),
            ("vault_tag", "a" * 16),
            ("source", "f" * 64),
            ("digest", "c" * 64),
            ("mode", "debug"),
            ("system", "ubuntu"),
            ("target", "aarch64-apple-darwin"),
            ("build", "0" * 20),
            ("counts", {}),
        ]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                reports = copy.deepcopy(self.reports)
                reports[1][field] = replacement
                trial.compare(reports, "three")

    def test_unsupported_platform_translated_cpu_and_ambiguous_target(self):
        for role, changes in [
            ("D", {"system": "other"}),
            ("B", {"omarchy_version": None}),
            ("C", {"target": "aarch64-unknown-linux-gnu-apple-darwin"}),
            ("A", {"target": "x86_64-unknown-linux-musl"}),
            ("D", {"build": "d" * 20}),
            ("C", {"system": "macos", "arch": "aarch64"}),
        ]:
            reports = copy.deepcopy(self.reports)
            for report in reports:
                if report["role"] == role:
                    report.update(changes)
            with self.subTest(role=role, changes=changes), self.assertRaises(ValueError):
                trial.compare(reports, "three")
        with (
            patch.object(trial, "system", return_value="macos"),
            patch.object(trial.subprocess, "check_output", return_value="1"),
            self.assertRaisesRegex(ValueError, "Rosetta"),
        ):
            trial.platform_record()

    def test_omarchy_install_is_distinct_from_the_underlying_arch_distribution(self):
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, {"OMARCHY_PATH": temp}):
            root = Path(temp)
            self.assertIsNone(trial.omarchy_version())
            (root / "version").write_text("3.8.5\n")
            self.assertIsNone(trial.omarchy_version())
            (root / "bin").mkdir()
            (root / "bin/omarchy-version").touch()
            self.assertEqual(trial.omarchy_version(), "3.8.5")
            (root / "version").write_text("not a version")
            with self.assertRaises(ValueError):
                trial.omarchy_version()

    def test_upgrade_identity_and_each_manual_phase_need_a_distinct_launch(self):
        for i, changes in [
            (4, {"arch": "aarch64", "target": "aarch64-unknown-linux-gnu"}),
            (6, {"binary": "f" * 64}),
            (4, {"binary": self.reports[2]["binary"]}),
            (2, {"launch": self.reports[0]["launch"]}),
            (5, {"launch": None}),
        ]:
            reports = copy.deepcopy(self.reports)
            reports[i].update(changes)
            with self.subTest(index=i, changes=changes), self.assertRaises(ValueError):
                trial.compare(reports, "three")
        for report in self.reports:
            report["profile"] = "dev"
        with self.assertRaisesRegex(ValueError, "daily release"):
            trial.compare(self.reports, "three")

    def test_rollback_archive_and_offline_continuation(self):
        for phase, field, value in [
            ("upgrade", "digest", "9" * 64),
            ("upgrade", "source", "1" * 64),
            ("restored", "verified_forks", 0),
            ("restored", "digest", "9" * 64),
            ("continued", "digest", self.reports[-2]["digest"]),
            ("moved", "digest", self.reports[-2]["digest"]),
        ]:
            with self.subTest(phase=phase, field=field), self.assertRaises(ValueError):
                reports = copy.deepcopy(self.reports)
                for report in reports:
                    if report["phase"] == phase:
                        report[field] = value
                trial.compare(reports, "three")


@unittest.skipUnless(WRITER, "Set SANXIU_TRIAL_WRITER to the actual local binary")
class FieldToolTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.writer = Path(WRITER)
        self.root = Path(work.name) / "A"
        self.vault = self.root / "vault"
        trial.init(self.root, self.writer, "A", CODE)

    def prepare(self):
        # Unit fixture only. Exercise the GUI-equivalent preconditions in an
        # isolated database. The field tool itself never issues writable SQL.
        with sqlite3.connect(self.vault / "library.sqlite") as db:
            db.execute("UPDATE sheets SET deleted=1 WHERE id='废纸篓'")
            db.execute("INSERT INTO trash VALUES('废纸篓','sheet','inbox',4,'batch',1999999999)")
        db.close()
        (self.vault / "preferences.json").write_text('{"schema_version":1,"preview_lines":1}')

    def test_trial_guard_digest_and_no_user_content(self):
        with self.assertRaises(FileExistsError):
            trial.init(self.root, self.writer, "A", CODE)
        with self.assertRaisesRegex(ValueError, "Trash"):
            trial.capture(self.root, self.writer, "joined")
        self.prepare()
        report = trial.capture(self.root, self.writer, "joined")
        self.assertEqual(report["counts"]["versions"], 1)
        text = json.dumps(report, ensure_ascii=False)
        for private in (str(self.root), trial.RECORD, trial.PAYLOAD, "接力", "试用", "payload.txt"):
            self.assertNotIn(private, text)
        with trial.snapshot(self.vault) as db:
            self.assertEqual(trial.digest(db), report["digest"])
            with self.assertRaises(sqlite3.OperationalError):
                db.execute("DELETE FROM versions")
            with self.assertRaises(BlockingIOError):
                trial.capture(self.root, self.writer, "joined")
        with self.assertRaisesRegex(ValueError, "Missing B0"):
            trial.capture(self.root, self.writer, "dual")
        (self.root / "trial.json").write_text(json.dumps({"role": "A", "run": "a" * 16}))
        with self.assertRaisesRegex(ValueError, "Wrong trial"):
            trial.capture(self.root, self.writer, "joined")

    def test_mixed_notes_never_reach_the_shared_digest(self):
        self.prepare()
        trial.run(self.root, self.writer, "new-sheet", stdin="Synthetic unrelated note")
        with (
            patch.object(trial, "digest", side_effect=AssertionError("Mixed vault hashed")),
            self.assertRaisesRegex(ValueError, "Unexpected trial notes"),
        ):
            trial.capture(self.root, self.writer, "joined")

    def test_extra_text_in_live_or_trashed_note_blocks_digest(self):
        self.prepare()
        for key, reason in (("双改", "trial notes"), ("接力", "handoff text"), ("废纸篓", "trash contents")):
            with self.subTest(key=key), sqlite3.connect(self.vault / "library.sqlite") as db:
                db.execute(
                    "UPDATE checkpoints SET source='Synthetic unrelated text' WHERE sheet_id=?", (key,)
                )
                db.commit()
                with (
                    patch.object(trial, "digest", side_effect=AssertionError("Unrelated text hashed")),
                    self.assertRaisesRegex(ValueError, reason),
                ):
                    trial.capture(self.root, self.writer, "joined")
                db.execute("UPDATE checkpoints SET source=? WHERE sheet_id=?", (key, key))
            db.close()

    def test_wrong_vault_or_foreign_archive_blocked_before_opening_writer(self):
        (self.root / "trial.json").write_text(json.dumps({"role": "A", "run": "a" * 16}))
        recovery = self.root.parent / "D"
        trial.init(recovery, self.writer, "D", CODE)
        archive = self.root.parent / "archive"
        archive.mkdir()
        (archive / f"01-{hashlib.sha256(CODE.encode()).hexdigest()[:16]}-sample.bundle").touch()
        (archive / "01-ffffffffffffffff-sample.bundle").touch()
        with patch.object(trial, "run", side_effect=AssertionError("Unexpected writer invocation")):
            with self.assertRaisesRegex(ValueError, "Wrong trial"):
                trial.launch(self.root, self.writer)
            with self.assertRaisesRegex(ValueError, "dedicated trial archive"):
                trial.restore(recovery, self.writer, archive)
        self.assertFalse((recovery / "vault").exists())

    def test_report_is_private_and_never_overwrites_or_follows_a_link(self):
        self.prepare()
        output = self.root.parent / "joined-A.json"

        def invoke(path, *args):
            return subprocess.run(
                [sys.executable, "-B", trial.__file__, *args, "--writer", self.writer, "--output", path],
                check=False,
                capture_output=True,
                text=True,
            )

        result = invoke(output, "capture", self.root, "joined")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertEqual(output.stat().st_mode & 0o777, 0o600)
        original = output.read_bytes()
        self.assertEqual(json.loads(original)["phase"], "joined")
        for phase in ("joined", "dual"):
            result = invoke(output, "capture", self.root, phase)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("new report path", result.stderr)
        with self.assertRaises(FileExistsError):
            trial.save_report(output, "late writer")
        self.assertEqual(output.read_bytes(), original)
        dangling = self.root.parent / "link.json"
        target = self.root.parent / "absent"
        dangling.symlink_to(target)
        with self.assertRaises(FileExistsError):
            trial.save_report(dangling, "unsafe")
        self.assertFalse(target.exists())
        for path in (dangling, self.vault / "report.json"):
            self.assertIn("new report path", invoke(path, "capture", self.root, "joined").stderr)
        recovery = self.root.parent / "D"
        trial.init(recovery, self.writer, "D", CODE)
        self.assertIn("new report path", invoke(output, "restore", recovery, self.root.parent).stderr)
        self.assertFalse((recovery / "vault").exists())
        self.assertEqual(output.read_bytes(), original)

    def test_capture_rejects_another_cli_than_the_last_gui_launch(self):
        self.prepare()
        actual = trial.identity(self.root, self.writer)
        with patch.object(trial, "run"), patch.object(trial, "identity", return_value=actual):
            trial.launch(self.root, self.writer)
        report = trial.capture(self.root, self.writer, "joined")
        self.assertRegex(report["launch"], "^[a-f0-9]{32}$")
        self.assertEqual(report["binary"], trial.binary_digest(self.writer))
        with (
            patch.object(trial, "identity", return_value=dict(actual, binary="0" * 64)),
            self.assertRaisesRegex(ValueError, "GUI launch"),
        ):
            trial.capture(self.root, self.writer, "joined")
        with (
            patch.object(trial, "run"),
            patch.object(trial, "identity", side_effect=[actual, dict(actual, build="0" * 20)]),
            self.assertRaisesRegex(ValueError, "changed while"),
        ):
            trial.launch(self.root, self.writer)
        self.assertFalse((self.root / "last-open.json").exists())

    def test_blank_peers_corrupt_blob_and_changed_local_preferences(self):
        for role in "BCD":
            path = self.root.parent / role
            trial.init(path, self.writer, role, CODE)
            self.assertFalse((path / "vault").exists())
        self.prepare()
        prefs = self.vault / "preferences.json"
        prefs.write_text('{"preview_lines":3}')
        with self.assertRaisesRegex(ValueError, "preview lines"):
            trial.capture(self.root, self.writer, "joined")
        prefs.write_text('{"preview_lines":1}')
        blob = self.vault / "assets" / trial.PAYLOAD[:12] / "payload.txt"
        blob.write_bytes(b"x" * blob.stat().st_size)
        with self.assertRaises(subprocess.CalledProcessError):
            trial.capture(self.root, self.writer, "joined")


if __name__ == "__main__":
    unittest.main()
