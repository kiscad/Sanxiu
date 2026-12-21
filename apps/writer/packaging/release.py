#!/usr/bin/env python3
"""Sign or check an offline release. No key or installer is trusted from the archive."""

import argparse
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

sys.dont_write_bytecode = True
from candidate import PAYLOAD, digest, require, verify

CHANNELS = {"dev": "dev", "stable": "daily"}
NAMESPACE = "sanxiu-offline-release-v1"
KEYGEN = "/usr/bin/ssh-keygen"
FILES = (*PAYLOAD, "release.json", "SHA256SUMS")
RECORD = "manifest.json"
SIGNATURE = RECORD + ".sig"
MAX_PACKAGE = 2 * 1024**3
MAX_METADATA = 64 * 1024
# Both the previous and next program must be able to read the local and
# repository formats after an update. New migrations require a new policy.
SUPPORTED = "schema 1..=2 (write 2) · repository 1..=2"


def policy(meta, channel, expected=None):
    require(meta["profile"] == CHANNELS[channel], "Wrong release channel")
    require(meta["formats"] == SUPPORTED, "Review format migration before updating")
    if channel == "stable":
        require(
            re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", meta["version"]),
            "Not a stable version",
        )
    if expected:
        require(meta["commit"] == expected, "Unexpected source commit")
    if platform.system() == "Linux":
        from linux import check_linux

        check_linux(meta)
    else:
        from mac_check import native_target

        require(meta["target"] == native_target(), "Wrong Mac architecture")


def signing_key(public):
    require(
        public.is_file()
        and not public.is_symlink()
        and public.stat().st_size < MAX_METADATA,
        "Supply a separately trusted Ed25519 public key",
    )
    parts = public.read_text().split()
    require(
        len(parts) >= 2
        and parts[0] == "ssh-ed25519"
        and re.fullmatch(r"[A-Za-z0-9+/=]+", parts[1]),
        "Expected an OpenSSH Ed25519 public key",
    )
    return " ".join(parts[:2])


def verify_signature(work, key):
    trusted = work / "allowed_signers"
    trusted.write_text(f"sanxiu {key}\n")
    with (work / RECORD).open("rb") as data:
        subprocess.run(
            [
                KEYGEN,
                "-Y",
                "verify",
                "-f",
                trusted,
                "-I",
                "sanxiu",
                "-n",
                NAMESPACE,
                "-s",
                work / SIGNATURE,
            ],
            stdin=data,
            check=True,
            stdout=subprocess.DEVNULL,
            timeout=30,
        )


def manifest(directory, channel, sequence):
    require(
        type(sequence) is int and 0 < sequence < 2**63,
        "Use a positive release sequence",
    )
    return {
        "format": 1,
        "channel": channel,
        "sequence": sequence,
        "candidate": digest(directory / "SHA256SUMS"),
    }


def sign(source, output, private, channel, sequence):
    """Only sign a local candidate that was built and reviewed by its owner."""
    meta = verify(source)
    policy(meta, channel)
    require(not os.path.lexists(output), "Select a new output file")
    key = signing_key(Path(str(private) + ".pub"))
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        work = Path(tmp)
        record = manifest(source, channel, sequence)
        (work / RECORD).write_text(json.dumps(record, sort_keys=True) + "\n")
        subprocess.run(
            [
                KEYGEN,
                "-Y",
                "sign",
                "-f",
                private.absolute(),
                "-n",
                NAMESPACE,
                work / RECORD,
            ],
            check=True,
            cwd=work,
        )
        verify_signature(work, key)
        staged = work / "release.zip"
        with zipfile.ZipFile(staged, "x", compression=zipfile.ZIP_STORED) as archive:
            for name in (RECORD, SIGNATURE):
                archive.write(work / name, name)
            for name in FILES:
                archive.write(source / name, name)
        check(staged, work / "check", key, channel, expected=meta["commit"])
        os.link(staged, output)
    return meta


def check(package, directory, key, channel, expected=None):
    """Materialize a private copy. Never extract a path or mode from the ZIP."""
    require(
        package.is_file()
        and not package.is_symlink()
        and 0 < package.stat().st_size <= MAX_PACKAGE,
        "Missing or oversized package",
    )
    directory.mkdir(mode=0o700)
    names = (RECORD, SIGNATURE, *FILES)
    with zipfile.ZipFile(package) as archive:
        require(
            sorted(archive.namelist()) == sorted(names), "Unexpected release members"
        )
        total = 0
        for name in names:
            entry = archive.getinfo(name)
            total += entry.file_size
            require(
                entry.compress_type == zipfile.ZIP_STORED
                and entry.file_size > 0
                and not entry.flag_bits & 1
                and total <= MAX_PACKAGE,
                "Unexpected archive size or compression",
            )
            if name in (RECORD, SIGNATURE, "release.json", "SHA256SUMS"):
                require(entry.file_size <= MAX_METADATA, "Oversized metadata")
            with archive.open(entry) as src, (directory / name).open("xb") as dst:
                shutil.copyfileobj(src, dst, 1024 * 1024)
            if name == SIGNATURE:
                verify_signature(directory, key)
    signed = json.loads((directory / RECORD).read_bytes())
    require(
        isinstance(signed, dict)
        and signed == manifest(directory, channel, signed.get("sequence")),
        "Channel or signed checksum mismatch",
    )
    meta = verify(directory)
    policy(meta, channel, expected)
    (directory / "writer").chmod(0o755)
    return meta, signed["sequence"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    sign_cmd = actions.add_parser("sign")
    sign_cmd.add_argument("source", type=Path)
    sign_cmd.add_argument("output", type=Path)
    sign_cmd.add_argument("--private-key", type=Path, required=True)
    sign_cmd.add_argument("--sequence", type=int, required=True)
    sign_cmd.add_argument("--channel", required=True, choices=CHANNELS)
    for name in ("verify", "apply", "rollback"):
        cmd = actions.add_parser(name)
        cmd.add_argument("package", type=Path)
        cmd.add_argument("--trusted-key", type=Path, required=True)
        cmd.add_argument("--channel", required=True, choices=CHANNELS)
        cmd.add_argument("--expect-commit")
    args = parser.parse_args()
    if args.action == "sign":
        sequence = args.sequence
        meta = sign(args.source, args.output, args.private_key, args.channel, sequence)
    else:
        key = signing_key(args.trusted_key)
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "candidate"
            meta, sequence = check(
                args.package,
                source,
                key,
                args.channel,
                args.expect_commit,
            )
            if args.action != "verify":
                from update import install

                install(source, meta, key, sequence, rollback=args.action == "rollback")
    print(args.channel, sequence, meta["commit"], meta["writer_sha256"])
    print(meta["version_text"])


if __name__ == "__main__":
    try:
        main()
    except (
        OSError,
        ValueError,
        KeyError,
        TypeError,
        subprocess.SubprocessError,
        zipfile.BadZipFile,
    ) as error:
        sys.exit(f"Release check failed · {error}")
