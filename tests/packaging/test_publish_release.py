#!/usr/bin/env python3
"""End-to-end tests for publish_release.py and sanxiu update Ed25519 verification."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PACKAGING = ROOT / "apps/sanxiu/packaging"
sys.path.insert(0, str(PACKAGING))
import publish_release


class PublishReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def _make_fake_candidate(self, folder: Path) -> None:
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "sanxiu").write_bytes(b"#!/bin/sh\necho fake\n")
        (folder / "sanxiu").chmod(0o755)
        (folder / "release.json").write_text(
            json.dumps(
                {
                    "version": "0.2.0",
                    "profile": "daily",
                    "target": "x86_64-unknown-linux-gnu",
                    "formats": "schema 1..=2 (write 2) · repository 2..=2",
                }
            ),
            encoding="utf-8",
        )
        (folder / "io.github.kiscad.Sanxiu.desktop").write_text(
            "[Desktop Entry]\nName=Sanxiu\nExec=sanxiu\nIcon=io.github.kiscad.Sanxiu\n",
            encoding="utf-8",
        )
        for icon in ("sanxiu.svg", "sanxiu-128.png", "sanxiu-512.png", "sanxiu.png"):
            (folder / icon).write_bytes(b"icon-bytes-" + icon.encode())

    def test_pack_linux_pkgbuild_manifest_and_ed25519_signing(self):
        cand = self.root / "cand"
        dist = self.root / "dist"
        self._make_fake_candidate(cand)

        tar_path = dist / "sanxiu-v0.2.0-linux-x86_64.tar.gz"
        publish_release.pack_linux(cand, tar_path)
        self.assertTrue(tar_path.is_file())

        # Create dummy .deb and Arch package to verify manifest includes them
        (dist / "sanxiu_0.2.0_amd64.deb").write_bytes(b"fake-deb")
        (dist / "sanxiu-0.2.0-1-x86_64.pkg.tar.zst").write_bytes(b"fake-arch")

        pkgbuild = dist / "PKGBUILD"
        publish_release.render_pkgbuild(
            "0.2.0", "kiscad/Sanxiu", publish_release.sha256_file(tar_path), pkgbuild
        )
        pkg_text = pkgbuild.read_text(encoding="utf-8")
        self.assertIn("pkgver=0.2.0", pkg_text)
        self.assertIn(publish_release.sha256_file(tar_path), pkg_text)

        key_pem = self.root / "release.pem"
        publish_release.keygen(key_pem)
        pub_hex = publish_release.extract_ed25519_pubkey_hex(key_pem)
        self.assertEqual(len(pub_hex), 64)

        publish_release.build_manifest(
            dist_dir=dist,
            version="0.2.0",
            sequence=2,
            repo="kiscad/Sanxiu",
            formats="schema 1..=2 (write 2) · repository 2..=2",
            notes="Test release notes",
            signing_key=key_pem,
        )

        manifest_path = dist / "latest.json"
        sig_path = dist / "latest.json.sig"
        sums_path = dist / "SHA256SUMS"
        self.assertTrue(manifest_path.is_file())
        self.assertTrue(sig_path.is_file())
        self.assertTrue(sums_path.is_file())

        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        linux_target = manifest["targets"]["x86_64-unknown-linux-gnu"]
        self.assertEqual(linux_target["deb"]["filename"], "sanxiu_0.2.0_amd64.deb")
        self.assertEqual(
            linux_target["arch"]["filename"], "sanxiu-0.2.0-1-x86_64.pkg.tar.zst"
        )

        # If a compiled sanxiu binary exists and allows file:// manifest URLs,
        # verify Rust ed25519-dalek against the OpenSSL signature.
        sanxiu_bin = ROOT / "target/debug/sanxiu"
        if not sanxiu_bin.is_file():
            sanxiu_bin = ROOT / "target/release/sanxiu"
        if sanxiu_bin.is_file():
            env = os.environ.copy()
            env["HOME"] = str(self.root / "home")
            env["XDG_CONFIG_HOME"] = str(self.root / "config")
            env["SANXIU_UPDATE_MANIFEST_URL"] = f"file://{manifest_path}"
            env["SANXIU_UPDATE_PUBLIC_KEY_HEX"] = pub_hex

            ok = subprocess.run(
                [str(sanxiu_bin), "update", "check"],
                env=env,
                capture_output=True,
                text=True,
            )
            if ok.returncode != 0 and "refusing non-https update url" in ok.stderr.lower():
                # Release/non-test builds enforce HTTPS-only update URLs; verify the
                # Ed25519 signature directly via OpenSSL instead.
                pub_der = self.root / "pub.der"
                sig_bin = self.root / "latest.sig.bin"
                pub_der.write_bytes(
                    bytes.fromhex("302a300506032b6570032100") + bytes.fromhex(pub_hex)
                )
                import base64

                sig_bin.write_bytes(
                    base64.b64decode(sig_path.read_text(encoding="utf-8").strip())
                )
                verify_ok = subprocess.run(
                    [
                        "openssl",
                        "pkeyutl",
                        "-verify",
                        "-pubin",
                        "-inkey",
                        str(pub_der),
                        "-keyform",
                        "DER",
                        "-rawin",
                        "-in",
                        str(manifest_path),
                        "-sigfile",
                        str(sig_bin),
                    ],
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(verify_ok.returncode, 0, verify_ok.stderr)
                manifest_path.write_text(
                    manifest_path.read_text(encoding="utf-8").replace("0.2.0", "0.2.9"),
                    encoding="utf-8",
                )
                verify_bad = subprocess.run(
                    [
                        "openssl",
                        "pkeyutl",
                        "-verify",
                        "-pubin",
                        "-inkey",
                        str(pub_der),
                        "-keyform",
                        "DER",
                        "-rawin",
                        "-in",
                        str(manifest_path),
                        "-sigfile",
                        str(sig_bin),
                    ],
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(verify_bad.returncode, 0)
            else:
                self.assertEqual(ok.returncode, 0, ok.stderr)
                self.assertIn("Update available: v0.1.0 -> v0.2.0", ok.stdout)

                # Tamper manifest and confirm fail-closed signature rejection
                manifest_path.write_text(
                    manifest_path.read_text(encoding="utf-8").replace("0.2.0", "0.2.9"),
                    encoding="utf-8",
                )
                bad = subprocess.run(
                    [str(sanxiu_bin), "update", "check"],
                    env=env,
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(bad.returncode, 0)
                self.assertIn("signature verification failed", bad.stderr.lower())


if __name__ == "__main__":
    unittest.main()
