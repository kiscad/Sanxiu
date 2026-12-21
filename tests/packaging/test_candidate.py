"""Candidate integrity and clean-archive checks with artificial data only."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/writer/packaging"))
import candidate


def make_report(root, target="x86_64-unknown-linux-gnu", source="a", profile="daily"):
    root.mkdir()
    version = (
        f"Sanxiu 0.1.0 · {profile} · {target} · release\n"
        f"source {source * 64}\nbuild {'b' * 20} · rustc 1.100.1\n"
        "schema 1..=2 (write 2) · repository 1..=2"
    )
    report = candidate.parse_version(version)
    for name in candidate.PAYLOAD:
        (root / name).write_text(name)
    report.update(
        commit="0" * 40,
        version_text=version,
        writer_sha256=candidate.digest(root / "writer"),
        archive_sha256=candidate.digest(root / "source.tar"),
    )
    (root / "release.json").write_text(json.dumps(report))
    checksums(root)
    return report


def checksums(root):
    files = (*candidate.PAYLOAD, "release.json")
    (root / "SHA256SUMS").write_text(
        candidate.sums({name: candidate.digest(root / name) for name in files})
    )


class CandidateTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_compare_requires_same_source_but_allows_different_native_targets(self):
        a, b, c = (self.root / name for name in "abc")
        make_report(a)
        make_report(b, target="aarch64-apple-darwin")
        self.assertEqual(len(candidate.compare([a, b])), 2)
        make_report(c, source="c")
        with self.assertRaisesRegex(ValueError, "source"):
            candidate.compare([a, c])

    def test_damage_missing_assets_and_incomplete_version_are_rejected(self):
        a = self.root / "a"
        report = make_report(a)
        (a / "writer").write_text("modified")
        with self.assertRaisesRegex(ValueError, "checksum"):
            candidate.verify(a)
        (a / "writer").write_text("writer")
        report["version_text"] = ""
        (a / "release.json").write_text(json.dumps(report))
        checksums(a)
        with self.assertRaisesRegex(ValueError, "build information"):
            candidate.verify(a)
        (a / candidate.ICONS[0]).unlink()
        with self.assertRaisesRegex(ValueError, "Missing"):
            candidate.verify(a)

    def test_archive_rejects_missing_module_or_resource_and_dirty_tree(self):
        repo = self.root / "repo"
        repo.mkdir()
        env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")

        def git(*args):
            subprocess.run(
                [
                    "git",
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    *args,
                ],
                cwd=repo,
                env=env,
                check=True,
                capture_output=True,
            )

        git("init", "-q")
        for name in (*candidate.REQUIRED, "xtask/Cargo.toml", "tests/smoke"):
            path = repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)
        with patch.object(candidate, "ROOT", repo):
            with self.assertRaisesRegex(ValueError, "Commit"):
                candidate.clean_commit()
            for i, name in enumerate(
                ["apps/writer/src/main.rs", "apps/writer/assets/sanxiu.svg"]
            ):
                path = repo / name
                path.unlink()
                git("add", ".")
                git("commit", "-qm", "test-only")
                commit = candidate.clean_commit()
                with self.assertRaisesRegex(ValueError, name):
                    candidate.unpack(
                        commit, self.root / "archive.tar", self.root / str(i)
                    )
                path.write_text(name)


if __name__ == "__main__":
    unittest.main()
