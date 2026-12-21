"""Use disposable release keys and simulated candidates only."""

import platform
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/writer/packaging"))
import release
from test_linux import checksums, mock_candidate


@unittest.skipUnless(platform.system() == "Linux", "Linux release fixture")
class ReleaseFixture(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.home = self.root / "home"
        self.home.mkdir()
        self.env = {"HOME": str(self.home), "PATH": "/usr/bin:/bin"}
        self.key = self.root / "test-secret"
        self.pub = Path(str(self.key) + ".pub")
        self.generate(self.key)
        self.source = self.root / "candidate"
        self.package = self.root / "first.zip"
        mock_candidate(self.source, "a")
        self.sign(self.source, self.package, 1)

    def generate(self, key):
        subprocess.run(
            [release.KEYGEN, "-q", "-t", "ed25519", "-N", "", "-f", key],
            env=self.env,
            cwd=self.root,
            check=True,
        )

    def cli(self, *args, fail=False):
        out = subprocess.run(
            [sys.executable, "-B", release.__file__, *args],
            check=False,
            cwd=self.root,
            env=self.env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(out.returncode != 0, fail, out)
        self.assertNotIn("Traceback", out.stderr)
        return out

    def sign(self, source, package, sequence, channel="stable", fail=False):
        return self.cli(
            "sign",
            source,
            package,
            "--private-key",
            self.key,
            "--channel",
            channel,
            "--sequence",
            str(sequence),
            fail=fail,
        )

    def check(self, package, *extra, key=None, channel="stable", fail=False):
        return self.cli(
            "verify",
            package,
            "--trusted-key",
            key or self.pub,
            "--channel",
            channel,
            *extra,
            fail=fail,
        )


class ReleaseTests(ReleaseFixture):
    def test_signature_requires_the_expected_key_channel_commit_and_complete_input(
        self,
    ):
        self.assertIn(
            "stable 1", self.check(self.package, "--expect-commit", "0" * 40).stdout
        )
        self.check(self.package, "--expect-commit", "1" * 40, fail=True)
        self.check(self.package, channel="dev", fail=True)
        other = self.root / "wrong-key"
        self.generate(other)
        self.check(self.package, key=Path(str(other) + ".pub"), fail=True)
        self.sign(self.source, self.package, 2, fail=True)
        good = self.package.read_bytes()
        for cut in (1, len(good) // 2, len(good) - 24):
            self.package.write_bytes(good[:cut])
            self.check(self.package, fail=True)
        self.package.write_bytes(good)
        self.check(self.package)

    def test_changed_payload_regenerated_checksums_and_unexpected_members_fail_closed(
        self,
    ):
        edited = self.root / "altered.zip"
        for name in (
            "writer",
            "manifest.json",
            "SHA256SUMS",
            "manifest.json.sig",
            "../extra",
        ):
            with (
                zipfile.ZipFile(self.package) as good,
                zipfile.ZipFile(edited, "w") as out,
            ):
                for entry in good.namelist():
                    payload = good.read(entry)
                    out.writestr(entry, payload if name != entry else b"corrupted")
                if name == "../extra":
                    out.writestr(name, b"x")
            self.check(edited, fail=True)
            self.assertFalse((self.root / "extra").exists())

        # Merely recreating all unkeyed checksums cannot authorize a new candidate.
        mock_candidate(self.root / "changed", "b")
        with zipfile.ZipFile(self.package) as good, zipfile.ZipFile(edited, "w") as out:
            for entry in good.namelist():
                if entry in release.FILES:
                    out.write(self.root / "changed" / entry, entry)
                else:
                    out.writestr(entry, good.read(entry))
        self.check(edited, fail=True)

    def test_signing_rejects_wrong_architecture_channel_format_or_sequence(self):
        out = self.root / "bad.zip"
        self.sign(self.source, out, 1, "dev", fail=True)
        self.sign(self.source, out, 0, fail=True)
        meta = self.source / "release.json"
        original = meta.read_text()
        for old, new in [
            (platform.machine(), "other"),
            ("write 2", "write 3"),
            ("repository 1..=2", "repository 1..=5"),
            ("0.1.0", "0.1.0-dev"),
        ]:
            self.assertIn(old, original)
            meta.write_text(original.replace(old, new))
            checksums(self.source)
            self.sign(self.source, out, 1, fail=True)
            self.assertFalse(out.exists())
        dev = self.root / "dev"
        mock_candidate(dev, "c", "dev")
        self.sign(dev, out, 2, "dev")
        self.check(out, channel="dev")
        self.check(out, channel="stable", fail=True)


if __name__ == "__main__":
    unittest.main()
