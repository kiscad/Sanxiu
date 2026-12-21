"""Switch a user installation only after release.py has verified a private copy."""

import fcntl
import json
import os
import platform
import re
import shutil
import tempfile
from pathlib import Path

import mac_bundle
from candidate import digest, require, run
from linux import Installer


def inventory(directory):
    """Bind all installed bytes, including the regenerated launcher or Mac bundle."""
    files = {}
    for file in directory.rglob("*"):
        require(not file.is_symlink(), "Unexpected link in installation")
        if not file.is_dir():
            require(file.is_file(), "Unexpected installed file")
            files[str(file.relative_to(directory))] = digest(file)
    return files


class MacInstaller(Installer):
    """Reuse the user-only version switch and keep Finder and CLI in sync."""

    def __init__(self, profile):
        super().__init__(profile)
        self.app = "Sanxiu Dev.app" if profile == "dev" else "Sanxiu.app"
        self.links = {
            Path.home() / "Applications" / self.app: self.app,
            self.bin: Path(self.app) / mac_bundle.EXEC,
        }

    def inspect(self, folder, execute=False):
        require(
            folder and folder.is_dir() and not folder.is_symlink(), "Missing Mac app"
        )
        app = folder / self.app
        require(app.is_dir() and not app.is_symlink(), "Invalid Mac app")
        binary = app / mac_bundle.EXEC
        require(
            binary.is_file() and not binary.is_symlink() and os.access(binary, os.X_OK),
            "Missing or invalid Mac executable",
        )
        run("/usr/bin/codesign", "--verify", "--strict", app)
        return json.loads((folder / "release.json").read_text())

    def install(self, source, authorize):
        meta = json.loads((source / "release.json").read_text())
        version = self.root / "versions" / meta["writer_sha256"]
        if not os.path.lexists(version):
            with tempfile.TemporaryDirectory(dir=self.root) as temp:
                stage = Path(temp) / version.name
                stage.mkdir()
                mac_bundle.package(source, stage)
                shutil.copyfile(source / "release.json", stage / "release.json")
                require(self.inspect(stage) == meta, "Changed staged application")
                authorize(stage)
                authorize = None
                stage.rename(version)
        require(
            self.inspect(version) == meta, "Mac release differs from signed package"
        )
        self.publish(version, authorize)


def pin(manager, data):
    with tempfile.TemporaryDirectory(dir=manager.root) as tmp:
        path = Path(tmp) / "policy"
        with path.open("x") as file:
            json.dump(data, file, sort_keys=True)
            file.flush()
            os.fsync(file.fileno())
        os.replace(path, manager.policy)


def version_number(version):
    return tuple(map(int, re.match(r"\d+\.\d+\.\d+", version)[0].split(".")))


def controlled(manager, source, meta, key, sequence, rollback):
    manager.check_links(True)
    other = shutil.which(manager.command)
    require(
        not other or Path(other).absolute() == manager.bin,
        "Another installation is on PATH. Update it through its package manager.",
    )
    current = manager.target(manager.current)
    previous = manager.target(manager.previous)
    target = meta["writer_sha256"]
    signed = digest(source / "SHA256SUMS")
    enrolled = os.path.lexists(manager.policy)
    data = {"key": key, "highest": 0, "version": "0.0.0", "releases": {}}
    if enrolled:
        require(
            manager.policy.is_file() and not manager.policy.is_symlink(),
            "Invalid local trust file",
        )
        data = json.loads(manager.policy.read_text())
        require(data["key"] == key, "Different pinned release key")
    elif current:
        require(
            current.name == target and platform.system() == "Linux",
            "First enroll the exact installed version",
        )
    records = data["releases"]
    if current:
        active = manager.inspect(current, execute=False)
        require(active["formats"] == meta["formats"], "Cannot migrate formats here")
        if enrolled:
            require(
                inventory(current) == records[current.name]["files"],
                "Active version changed",
            )
    record = records.get(target)
    if record:
        require(
            record["sequence"] == sequence and record["signed"] == signed,
            "Different package for this build",
        )
    if rollback:
        require(
            enrolled
            and current
            and previous
            and previous.name == target
            and previous != current
            and record
            and sequence < records[current.name]["sequence"],
            "Rollback requires the exact signed previous release",
        )
    else:
        require(
            sequence > data["highest"] or (record and sequence == data["highest"]),
            "Stale release. Use rollback for the signed previous build.",
        )
        require(
            version_number(meta["version"]) >= version_number(data["version"]),
            "Version downgrade blocked",
        )
    version = manager.root / "versions" / target
    if os.path.lexists(version):
        require(
            version.is_dir() and not version.is_symlink(), "Unsafe version directory"
        )
        if record:
            require(inventory(version) == record["files"], "Archived version changed")
        elif platform.system() == "Darwin":
            raise ValueError("Unregistered Mac application")

    def authorize(folder):
        # Write the pin first. A crash before the symlink switch is recoverable
        # by applying this identical signed package again.
        if not rollback:
            data["highest"] = sequence
            data["version"] = meta["version"]
        records[target] = {
            "sequence": sequence,
            "signed": signed,
            "files": inventory(folder),
        }
        pin(manager, data)

    manager.install(source, authorize)


def install(source, meta, key, sequence, rollback):
    cls = MacInstaller if platform.system() == "Darwin" else Installer
    manager = cls(meta["profile"])
    manager.root.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(not manager.root.is_symlink(), "Unsafe installation root")
    versions = manager.root / "versions"
    versions.mkdir(mode=0o700, exist_ok=True)
    require(not versions.is_symlink(), "Unsafe version storage")
    fd = os.open(manager.root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        manager.recover_activation()
        controlled(manager, source, meta, key, sequence, rollback)
    finally:
        os.close(fd)
