"""Offline synthetic checks. Test data here is not evidence from physical devices."""

import copy
import hashlib
import json
import os
import sqlite3
import subprocess
import tempfile
import unittest
from pathlib import Path

import machine_trial as trial

CODE = "0123456789abcdef"
WRITER = os.getenv("SANXIU_TRIAL_WRITER")


def simulated():
    phases = {"upgrade": "dual", "rollback": "dual", "restored": "archive"}
    for phase, roles in trial.ROLES.items():
        for role in roles:
            up = phase == "upgrade"
            yield {
                "role": role,
                "phase": phase,
                "format": 1,
                "run": CODE,
                "mode": "release",
                "version": "0.1.0",
                "source": ("2" if up else "1") * 64,
                "build": ("e" if up else role.lower()) * 20,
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
        self.assertEqual(len(trial.compare(self.reports[:8], "two")), 4)
        self.assertEqual(list(trial.compare(self.reports[:2])), ["joined"])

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
        blob = self.vault / "assets" / trial.PAYLOAD[:2] / trial.PAYLOAD
        blob.write_bytes(b"x" * blob.stat().st_size)
        with self.assertRaises(subprocess.CalledProcessError):
            trial.capture(self.root, self.writer, "joined")


if __name__ == "__main__":
    unittest.main()
