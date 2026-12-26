#!/usr/bin/env python3
"""Release packaging, manifest generation, PKGBUILD rendering and Ed25519 signing."""

import argparse
import base64
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from datetime import datetime, timezone
from pathlib import Path

sys.dont_write_bytecode = True

LINUX_ARCHIVE_FILES = (
    "sanxiu",
    "release.json",
    "io.github.kiscad.Sanxiu.desktop",
    "sanxiu.svg",
    "sanxiu-128.png",
    "sanxiu-512.png",
    "sanxiu.png",
)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def pack_linux(candidate_dir: Path, output: Path) -> None:
    output.parent.mkdir(parents=True, exist_ok=True)
    with tarfile.open(output, "w:gz") as tar:
        for name in LINUX_ARCHIVE_FILES:
            src = candidate_dir / name
            if not src.is_file():
                raise FileNotFoundError(f"Missing required candidate file: {src}")
            info = tar.gettarinfo(str(src), arcname=name)
            info.uid = 0
            info.gid = 0
            info.uname = "root"
            info.gname = "root"
            info.mode = 0o755 if name == "sanxiu" else 0o644
            with src.open("rb") as f:
                tar.addfile(info, f)


def pack_macos(app_dir: Path, release_json: Path, output: Path) -> None:
    if not app_dir.is_dir() or not app_dir.name.endswith(".app"):
        raise ValueError(f"Expected a .app bundle directory: {app_dir}")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tarfile.open(output, "w:gz") as tar:
        tar.add(app_dir, arcname=app_dir.name)
        tar.add(release_json, arcname="release.json")


def render_pkgbuild(version: str, repo: str, linux_tar_sha256: str, output: Path) -> None:
    tag = f"v{version}"
    tar_name = f"sanxiu-{tag}-linux-x86_64.tar.gz"
    content = f"""# Maintainer: Sanxiu Maintainers <https://github.com/{repo}>
pkgname=sanxiu-bin
pkgver={version}
pkgrel=1
pkgdesc="Sanxiu — a local-first workspace for learning and writing"
arch=('x86_64')
url="https://github.com/{repo}"
license=('MIT' 'Apache-2.0')
depends=('gcc-libs' 'libxcb' 'libxkbcommon' 'libxkbcommon-x11' 'fontconfig' 'vulkan-icd-loader')
provides=('sanxiu')
conflicts=('sanxiu')
source=("https://github.com/{repo}/releases/download/{tag}/{tar_name}")
sha256sums=('{linux_tar_sha256}')

package() {{
  install -Dm755 "$srcdir/sanxiu" "$pkgdir/usr/bin/sanxiu"
  install -Dm644 "$srcdir/io.github.kiscad.Sanxiu.desktop" \\
    "$pkgdir/usr/share/applications/io.github.kiscad.Sanxiu.desktop"
  install -Dm644 "$srcdir/sanxiu.svg" \\
    "$pkgdir/usr/share/icons/hicolor/scalable/apps/io.github.kiscad.Sanxiu.svg"
  install -Dm644 "$srcdir/sanxiu-128.png" \\
    "$pkgdir/usr/share/icons/hicolor/128x128/apps/io.github.kiscad.Sanxiu.png"
  install -Dm644 "$srcdir/sanxiu-512.png" \\
    "$pkgdir/usr/share/icons/hicolor/512x512/apps/io.github.kiscad.Sanxiu.png"
  install -Dm644 "$srcdir/release.json" "$pkgdir/usr/lib/sanxiu/release.json"
  install -dm755 "$pkgdir/usr/lib/sanxiu"
  printf 'arch\\n' > "$pkgdir/usr/lib/sanxiu/install-mode"
}}
"""
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(content, encoding="utf-8")


def sign_ed25519(data_path: Path, pem_key_path: Path, sig_output: Path) -> None:
    with tempfile.TemporaryDirectory() as tmp:
        raw_sig = Path(tmp) / "sig.bin"
        subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-sign",
                "-inkey",
                str(pem_key_path),
                "-rawin",
                "-in",
                str(data_path),
                "-out",
                str(raw_sig),
            ],
            check=True,
        )
        sig_bytes = raw_sig.read_bytes()
        if len(sig_bytes) != 64:
            raise ValueError(f"Expected 64-byte Ed25519 signature, got {len(sig_bytes)}")
        sig_output.write_text(base64.b64encode(sig_bytes).decode("ascii") + "\n", encoding="utf-8")


def extract_ed25519_pubkey_hex(pem_key_path: Path) -> str:
    der = subprocess.check_output(
        ["openssl", "pkey", "-in", str(pem_key_path), "-pubout", "-outform", "DER"]
    )
    # SubjectPublicKeyInfo for Ed25519 is 44 bytes: 12-byte ASN.1 header + 32-byte raw public key
    if len(der) != 44:
        raise ValueError(f"Unexpected Ed25519 SPKI DER length: {len(der)}")
    return der[-32:].hex()


def keygen(output_pem: Path) -> None:
    if output_pem.exists():
        raise FileExistsError(f"Refusing to overwrite existing key: {output_pem}")
    output_pem.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(output_pem)],
        check=True,
    )
    os.chmod(output_pem, 0o600)
    pub_hex = extract_ed25519_pubkey_hex(output_pem)
    print(f"Private key saved to: {output_pem}")
    print(f"Public key (32-byte hex for crates/sanxiu-updater/src/lib.rs): {pub_hex}")


def build_manifest(
    dist_dir: Path,
    version: str,
    sequence: int,
    repo: str,
    formats: str,
    notes: str,
    signing_key: Path | None,
) -> None:
    tag = f"v{version}"
    base_url = f"https://github.com/{repo}/releases/download/{tag}"

    def asset_entry(filename: str) -> dict | None:
        path = dist_dir / filename
        if not path.is_file():
            return None
        return {
            "filename": filename,
            "url": f"{base_url}/{filename}",
            "sha256": sha256_file(path),
            "size": path.stat().st_size,
        }

    targets = {}
    deb = asset_entry(f"sanxiu_{version}_amd64.deb")
    arch = asset_entry(f"sanxiu-{version}-1-x86_64.pkg.tar.zst")
    linux_tar = asset_entry(f"sanxiu-{tag}-linux-x86_64.tar.gz")
    if linux_tar or deb or arch:
        primary = linux_tar or deb or arch
        entry = dict(primary)
        if deb:
            entry["deb"] = deb
        if arch:
            entry["arch"] = arch
        targets["x86_64-unknown-linux-gnu"] = entry

    dmg = asset_entry(f"sanxiu-{tag}-macos-arm64.dmg")
    mac_tar = asset_entry(f"sanxiu-{tag}-macos-arm64.tar.gz")
    if mac_tar or dmg:
        primary = mac_tar or dmg
        entry = dict(primary)
        if dmg:
            entry["dmg"] = dmg
        targets["aarch64-apple-darwin"] = entry

    if not targets:
        raise ValueError(f"No release packages found in {dist_dir}")

    manifest = {
        "schema": 1,
        "version": version,
        "tag": tag,
        "sequence": sequence,
        "published_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "formats": formats,
        "release_url": f"https://github.com/{repo}/releases/tag/{tag}",
        "notes": notes,
        "targets": targets,
    }

    manifest_path = dist_dir / "latest.json"
    manifest_bytes = (
        json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    ).encode("utf-8")
    manifest_path.write_bytes(manifest_bytes)

    sig_b64 = ""
    if signing_key is not None:
        sign_ed25519(manifest_path, signing_key, dist_dir / "latest.json.sig")
        sig_b64 = (dist_dir / "latest.json.sig").read_text(encoding="utf-8").strip()

    # Also write an invisible release-body footer comment so GitHub Releases only needs
    # to attach the 3 user-facing installers (.deb, .pkg.tar.zst, .dmg).
    manifest_b64 = base64.b64encode(manifest_bytes).decode("ascii")
    footer = f"<!-- sanxiu-release-manifest {manifest_b64} {sig_b64} -->\n"
    body_lines = []
    if notes.strip():
        body_lines.append(notes.strip())
        body_lines.append("")
    body_lines.append(footer)
    (dist_dir / "release-body.md").write_text("\n".join(body_lines), encoding="utf-8")

    # Compute SHA256SUMS for all release artifacts (excluding SHA256SUMS itself)
    checksums = []
    for item in sorted(dist_dir.iterdir()):
        if item.is_file() and item.name != "SHA256SUMS":
            checksums.append(f"{sha256_file(item)}  {item.name}\n")
    (dist_dir / "SHA256SUMS").write_text("".join(checksums), encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_linux = sub.add_parser("pack-linux")
    p_linux.add_argument("candidate", type=Path)
    p_linux.add_argument("output", type=Path)

    p_mac = sub.add_parser("pack-macos")
    p_mac.add_argument("app", type=Path)
    p_mac.add_argument("release_json", type=Path)
    p_mac.add_argument("output", type=Path)

    p_pkg = sub.add_parser("render-pkgbuild")
    p_pkg.add_argument("--version", required=True)
    p_pkg.add_argument("--repo", default="kiscad/Sanxiu")
    p_pkg.add_argument("--linux-tar", type=Path, required=True)
    p_pkg.add_argument("--output", type=Path, required=True)

    p_man = sub.add_parser("manifest")
    p_man.add_argument("--dist-dir", type=Path, required=True)
    p_man.add_argument("--version", required=True)
    p_man.add_argument("--sequence", type=int, required=True)
    p_man.add_argument("--repo", default="kiscad/Sanxiu")
    p_man.add_argument("--formats", required=True)
    p_man.add_argument("--notes", default="")
    p_man.add_argument("--signing-key", type=Path)

    p_key = sub.add_parser("keygen")
    p_key.add_argument("output", type=Path)

    args = parser.parse_args()
    if args.cmd == "pack-linux":
        pack_linux(args.candidate, args.output)
    elif args.cmd == "pack-macos":
        pack_macos(args.app, args.release_json, args.output)
    elif args.cmd == "render-pkgbuild":
        render_pkgbuild(args.version, args.repo, sha256_file(args.linux_tar), args.output)
    elif args.cmd == "manifest":
        build_manifest(
            args.dist_dir,
            args.version,
            args.sequence,
            args.repo,
            args.formats,
            args.notes,
            args.signing_key,
        )
    elif args.cmd == "keygen":
        keygen(args.output)


if __name__ == "__main__":
    main()
