#!/usr/bin/env python3
"""Manage trusted, locally built Linux candidates without root or vault access."""

import argparse
import contextlib
import ctypes.util
import fcntl
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
from candidate import digest, require, run, sums, verify

FILES = (
    "writer",
    "launcher.desktop",
    "release.json",
    "sanxiu.svg",
    "sanxiu-128.png",
    "sanxiu-512.png",
)


def desktop_exec(path):
    text = str(path)
    require(not any(c in text for c in "=\r\n\t"), "Unsupported launcher path")
    text = re.sub(r'(["`$\\])', r"\\\1", text)
    return '"' + text.replace("\\", "\\\\").replace("%", "%%") + '"'


def check_linux(meta):
    require(platform.system() == "Linux", "Build and install on Linux")
    require(
        meta["target"] == f"{platform.machine()}-unknown-linux-gnu",
        "Wrong native architecture or Linux ABI",
    )


def probe(binary, meta):
    check_linux(meta)
    require(
        digest(binary) == meta["writer_sha256"], "Installed binary checksum mismatch"
    )
    with tempfile.TemporaryDirectory() as temp:
        version = run(binary, "--version", cwd=temp, env={"HOME": temp})
    require(version == meta["version_text"], "Installed version differs from candidate")


def preflight():
    """Report optional integrations separately from the required toolchain."""
    require(platform.system() == "Linux", "Run preflight on Linux")
    missing = []
    for program in ("cargo", "rustc", "git", "cc", "c++", "pkg-config"):
        if not shutil.which(program):
            missing.append(program)
    print("Build tools", ", ".join(missing) + " missing" if missing else "OK")
    for lib in (
        "fontconfig",
        "wayland-client",
        "xkbcommon",
        "xkbcommon-x11",
        "xcb",
        "vulkan",
    ):
        print(lib, "found" if ctypes.util.find_library(lib) else "not detected")
    clang = os.getenv("LIBCLANG_PATH")
    has_clang = (
        any(Path("/usr/lib").glob("libclang.so*"))
        or any(Path("/usr/lib").glob("llvm-*/lib/libclang.so*"))
        or bool(clang and Path(clang).exists())
        or bool(ctypes.util.find_library("clang"))
    )
    print("libclang (bindgen)", "found" if has_clang else "check LIBCLANG_PATH")
    for executable in ("fc-list", "ssh", "fcitx5", "desktop-file-validate"):
        print(executable, "found" if shutil.which(executable) else "not detected")
    require(not missing, "Missing build tools")


class Installer:
    def __init__(self, profile):
        require(profile in ("dev", "daily"), "Unknown profile")
        self.profile = profile
        self.command = "writer-dev" if profile == "dev" else "writer"
        self.app_id = "io.github.kiscad.Sanxiu" + (".Dev" if profile == "dev" else "")
        home = Path.home()
        data = Path(os.getenv("XDG_DATA_HOME", ""))
        if not data.is_absolute():
            data = home / ".local/share"
        self.root = home / ".local/lib/sanxiu" / profile
        self.policy = self.root / "signed-releases.json"
        self.current = self.root / "current"
        self.previous = self.root / "previous"
        self.saved_previous = self.root / ".previous-before-switch"
        self.bin = home / ".local/bin" / self.command
        self.links = {
            self.bin: "writer",
            data / "applications" / (self.app_id + ".desktop"): "launcher.desktop",
        }
        for folder, file in (
            ("scalable", "sanxiu.svg"),
            ("128x128", "sanxiu-128.png"),
            ("512x512", "sanxiu-512.png"),
        ):
            icon = (
                data
                / "icons/hicolor"
                / folder
                / "apps"
                / (self.app_id + Path(file).suffix)
            )
            self.links[icon] = file

    def target(self, ref):
        if not os.path.lexists(ref):
            return None
        require(ref.is_symlink(), "Unexpected file at managed version link")
        relative = os.readlink(ref)
        require(
            re.fullmatch(r"versions/[a-f0-9]{64}", relative), "Invalid version link"
        )
        return self.root / relative

    def move_ref(self, ref, path):
        self.target(ref)
        with tempfile.TemporaryDirectory(dir=self.root) as temp:
            link = Path(temp) / "version"
            link.symlink_to(path.relative_to(self.root))
            os.replace(link, ref)

    def check_links(self, allow_missing):
        for path, name in self.links.items():
            if allow_missing and not os.path.lexists(path):
                continue
            require(
                path.is_symlink() and os.readlink(path) == str(self.current / name),
                f"Unmanaged or missing entry: {path.name}",
            )

    def inspect(self, folder, execute=True):
        require(
            folder is not None and folder.is_dir() and not folder.is_symlink(),
            "No managed version",
        )
        names = {*FILES, "SHA256SUMS"}
        require(
            {p.name for p in folder.iterdir()} == names,
            "Unmanaged files in version directory",
        )
        require(
            all(
                (folder / n).is_file() and not (folder / n).is_symlink() for n in names
            ),
            "Unsafe version files",
        )
        actual = {name: digest(folder / name) for name in FILES}
        require(
            sums(actual) == (folder / "SHA256SUMS").read_text(),
            "Damaged local installation",
        )
        meta = json.loads((folder / "release.json").read_text())
        check_linux(meta)
        require(
            meta["profile"] == self.profile
            and folder.name == actual["writer"] == meta["writer_sha256"],
            "Unexpected release",
        )
        if execute:
            probe(folder / "writer", meta)
        return meta

    def launcher(self, source):
        template = (source / (self.app_id + ".desktop")).read_text()
        launcher = re.sub(
            r"(?m)^Exec=.*$",
            lambda _: f"Exec={desktop_exec(self.bin)}",
            template,
        )
        launcher = re.sub(r"(?m)^Icon=.*$", f"Icon={self.app_id}", launcher)
        require(
            f"Exec={desktop_exec(self.bin)}\n" in launcher
            and f"Icon={self.app_id}\n" in launcher,
            "Missing desktop metadata",
        )
        return launcher

    def install(self, source, authorize=None):
        meta = verify(source)
        check_linux(meta)
        self.check_links(True)
        require(meta["profile"] == self.profile, "Candidate profile does not match")
        version = self.root / "versions" / meta["writer_sha256"]
        if not os.path.lexists(version):
            with tempfile.TemporaryDirectory(dir=self.root) as temp:
                stage = Path(temp) / version.name
                stage.mkdir()
                for file in FILES:
                    if file != "launcher.desktop":
                        shutil.copy2(source / file, stage / file)
                launcher = self.launcher(source)
                (stage / "launcher.desktop").write_text(launcher)
                (stage / "SHA256SUMS").write_text(
                    sums({name: digest(stage / name) for name in FILES})
                )
                self.inspect(stage)
                if shutil.which("desktop-file-validate"):
                    subprocess.run(
                        ["desktop-file-validate", stage / "launcher.desktop"],
                        check=True,
                    )
                stage.rename(version)
        if authorize:
            self.inspect(version, execute=False)
            require(
                (version / "launcher.desktop").read_text() == self.launcher(source),
                "Installed launcher differs from signed candidate",
            )
            for file in FILES:
                if file != "launcher.desktop":
                    require(
                        digest(version / file) == digest(source / file),
                        "Installed file differs from signed candidate",
                    )
        self.inspect(version)
        self.publish(version, authorize)

    def publish(self, version, authorize):
        if authorize:
            authorize(version)
        for path, name in self.links.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            if not os.path.lexists(path):
                path.symlink_to(self.current / name)
        self.activate(version)

    def recover_activation(self):
        """Resolve a killed switch under the installation lock, before reading previous."""
        saved = self.target(self.saved_previous)
        if not saved:
            return
        current = self.target(self.current)
        require(current is not None, "Missing active version during switch recovery")
        if self.target(self.previous) == current:
            # We prepared previous, but never committed current. The old current
            # itself is the sentinel for a first upgrade without a prior rollback.
            if saved != current:
                os.replace(self.saved_previous, self.previous)
                return
            self.previous.unlink()
        self.saved_previous.unlink()

    def activate(self, version):
        old = self.target(self.current)
        if not old:
            self.move_ref(self.current, version)
            return
        if old == version:
            return
        self.inspect(old, execute=False)
        self.move_ref(self.saved_previous, self.target(self.previous) or old)
        try:
            self.move_ref(self.previous, old)
            # The only commit point for both the CLI and the desktop entry.
            self.move_ref(self.current, version)
        finally:
            # Cleanup must not turn a committed rollback into a reported failure.
            # A hard exit or I/O error leaves the marker for the next lock holder.
            with contextlib.suppress(OSError):
                self.recover_activation()

    def rollback(self):
        self.check_links(False)
        version = self.target(self.previous)
        self.inspect(version)
        self.activate(version)

    def remove(self):
        self.check_links(True)
        versions = list((self.root / "versions").iterdir())
        for path in versions:
            self.inspect(path, execute=False)
        for ref in (self.current, self.previous):
            self.target(ref)
        # Only remove known files in a verified installation. Never remove
        # arbitrary subtrees, the user's configuration or a vault.
        for link in (*self.links, self.current, self.previous):
            link.unlink(missing_ok=True)
        for path in versions:
            for name in (*FILES, "SHA256SUMS"):
                (path / name).unlink()
            path.rmdir()

    def check(self, strict=True):
        self.check_links(False)
        meta = self.inspect(self.target(self.current))
        require(
            f"Exec={desktop_exec(self.bin)}\n"
            in (self.current / "launcher.desktop").read_text(),
            "Launcher target mismatch",
        )
        for target in self.links:
            require(target.is_file(), "Broken desktop entry or icon")
        print("Desktop and absolute CLI target", meta["build"])
        print(
            run(
                self.bin,
                "doctor",
                cwd=self.root,
                env={k: v for k, v in os.environ.items() if k != "SANXIU_PROFILE"},
            )
        )
        if os.getenv("SANXIU_PROFILE", self.profile) != self.profile:
            print(
                "Warning · SANXIU_PROFILE overrides the installed profile in this shell",
                file=sys.stderr,
            )
        command = shutil.which(self.command)
        if not command or not os.path.samefile(command, self.bin):
            message = f"Set ~/.local/bin first in PATH before using {self.command} in a terminal"
            if strict:
                raise ValueError(message)
            print("Warning", message, file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    actions.add_parser("preflight")
    actions.add_parser("install").add_argument("candidate", type=Path)
    for action in ("check", "rollback", "uninstall"):
        actions.add_parser(action).add_argument(
            "--profile", choices=("daily", "dev"), default="daily"
        )
    args = parser.parse_args()
    if args.action == "preflight":
        return preflight()
    require(platform.system() == "Linux", "Requires Linux")
    if args.action == "install":
        source = args.candidate.resolve(strict=True)
        meta = verify(source)
        check_linux(meta)
        manager = Installer(meta["profile"])
        manager.root.mkdir(parents=True, exist_ok=True, mode=0o700)
        (manager.root / "versions").mkdir(exist_ok=True, mode=0o700)
    else:
        manager = Installer(args.profile)
    require(
        manager.root.is_dir() and not manager.root.is_symlink(),
        "Missing or invalid installation",
    )
    require(not (manager.root / "versions").is_symlink(), "Unsafe version storage")
    fd = os.open(manager.root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        manager.recover_activation()
        if args.action in ("install", "rollback"):
            require(
                not os.path.lexists(manager.policy),
                "Use release.py for signed updates and rollbacks",
            )
        if args.action == "uninstall":
            return manager.remove()
        if args.action == "install":
            manager.install(source)
        if args.action == "rollback":
            manager.rollback()
        manager.check(strict=args.action == "check")
    finally:
        os.close(fd)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"Linux packaging failed · {error}")
