"""Candidate integrity and clean-archive checks with artificial data only."""

import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/sanxiu/packaging"))
import candidate


def make_report(root, target="x86_64-unknown-linux-gnu", source="a", profile="daily"):
    root.mkdir()
    for name in candidate.PAYLOAD:
        (root / name).write_text(name)
    for name in candidate.LAUNCHERS:
        (root / name).write_bytes((Path(candidate.__file__).parent / name).read_bytes())
    files = {name: name.encode() for name in candidate.REQUIRED}
    files["Cargo.toml"] = source.encode()
    for name in (*candidate.ICONS, *candidate.LAUNCHERS):
        relative = "assets" if name in candidate.ICONS else "packaging"
        files[f"apps/sanxiu/{relative}/{name}"] = (root / name).read_bytes()
    commit = "0" * 40
    with tarfile.open(root / "source.tar", "w", pax_headers={"comment": commit}) as tar:
        for name, content in files.items():
            member = tarfile.TarInfo(name)
            member.size = len(content)
            tar.addfile(member, io.BytesIO(content))
    inventory, source_id = candidate.inspect_source(root / "source.tar", commit)
    (root / "source.SHA256SUMS").write_text(candidate.sums(inventory))
    version = (
        f"Sanxiu 0.1.0 · {profile} · {target} · release\n"
        f"source {source_id}\nbuild {'b' * 20} · rustc 1.100.1\n"
        "schema 1..=2 (write 2) · repository 2..=2"
    )
    report = candidate.parse_version(version)
    report.update(
        commit=commit,
        source_files=len(inventory),
        version_text=version,
        sanxiu_sha256=candidate.digest(root / "sanxiu"),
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
        (a / "sanxiu").write_text("modified")
        with self.assertRaisesRegex(ValueError, "checksum"):
            candidate.verify(a)
        (a / "sanxiu").write_text("sanxiu")
        report["version_text"] = ""
        (a / "release.json").write_text(json.dumps(report))
        checksums(a)
        with self.assertRaisesRegex(ValueError, "build information"):
            candidate.verify(a)
        (a / candidate.ICONS[0]).unlink()
        with self.assertRaisesRegex(ValueError, "Missing"):
            candidate.verify(a)

    def test_consistent_outer_checksums_do_not_replace_source_validation(self):
        for change, error in (
            ("broken-tar", "source archive"),
            ("removed-module", "Missing resource or module"),
            ("commit", "source commit"),
            ("manifest", "source inventory"),
            ("count", "source inventory"),
            ("binary-id", "source IDs"),
            ("icon", "Icon changed"),
            ("launcher", "Launcher changed"),
        ):
            with self.subTest(change=change):
                folder = self.root / change
                report = make_report(folder)
                archive = folder / "source.tar"
                if change == "broken-tar":
                    archive.write_bytes(b"source.tar")
                elif change == "removed-module":
                    original = archive.rename(folder / "original.tar")
                    with (
                        tarfile.open(original, "r:") as src,
                        tarfile.open(
                            archive, "w", pax_headers={"comment": report["commit"]}
                        ) as dst,
                    ):
                        for member in src:
                            if (
                                member.name
                                != "apps/sanxiu/src/sync/mod.rs"
                            ):
                                dst.addfile(member, src.extractfile(member))
                elif change == "commit":
                    report["commit"] = "1" * 40
                elif change == "manifest":
                    (folder / "source.SHA256SUMS").write_text("incomplete")
                elif change == "count":
                    report["source_files"] += 1
                elif change == "binary-id":
                    report["version_text"] = report["version_text"].replace(
                        report["source"], "f" * 64
                    )
                    report["source"] = "f" * 64
                elif change == "icon":
                    (folder / candidate.ICONS[0]).write_bytes(b"other icon")
                elif change == "launcher":
                    (folder / candidate.LAUNCHERS[0]).write_bytes(b"other launcher")
                report["archive_sha256"] = candidate.digest(archive)
                (folder / "release.json").write_text(json.dumps(report))
                checksums(folder)
                with self.assertRaisesRegex(ValueError, error):
                    candidate.verify(folder)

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
        for name in (
            *candidate.REQUIRED,
            "tools/read_file_library.py",
            "xtask/Cargo.toml",
            "tests/smoke",
        ):
            path = repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)
        with patch.object(candidate, "ROOT", repo):
            with self.assertRaisesRegex(ValueError, "Commit"):
                candidate.clean_commit()
            for i, name in enumerate(
                ["apps/sanxiu/src/main.rs", "apps/sanxiu/assets/sanxiu.svg"]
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
