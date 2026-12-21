"""Isolated field trial. Only 'open' launches the interactive sync client.
See docs/acceptance/machines.zh-CN.md. Requires Python 3.9+ and a local writer.
"""

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
import platform
import re
import secrets
import shutil
import sqlite3
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

FIXTURE = Path(__file__).resolve().with_suffix(".bundle")
FIXTURE_DIGEST = "efcd64124e6749fd85dca652df9b6a1bbd302665eab6ea9015c551ff2e884aa4"
RECORD = "SANXIU-TRIAL-FIXTURE"
PAYLOAD = hashlib.sha256(b"Sanxiu trial attachment v1\n").hexdigest()
ROLES = {
    "joined": "AB",
    "dual": "AB",
    "upgrade": "AB",
    "rollback": "AB",
    "reapply": "AB",
    "turns": "ABC",
    "archive": "ABC",
    "moved": "ABC",
    "restored": "D",
    "continued": "D",
}
BASELINE_PHASES = frozenset(("joined", "dual", "rollback"))
TWO_DEVICE_PHASES = BASELINE_PHASES | {"upgrade", "reapply"}
PREVIEW = {"A": 1, "B": 3, "C": 4}
# Stable v1 order and types from writer-store/src/drive.rs. The fixture digest
# is produced by VaultBundle::create, never by this script.
TABLES = (
    ("spaces", "id", "id,kind,name,sort_order"),
    ("nodes", "id", "id,space_id,parent_id,kind,name,manual_order,sort_mode,archived,deleted"),
    (
        "sheets",
        "id",
        "id,group_id,manual_order,markup,material,favorite,created_at,updated_at,head_rev,checkpoint_rev,deleted",
    ),
    ("checkpoints", "sheet_id,rev", "sheet_id,rev,source,objects_json,checksum"),
    ("changes", "sheet_id,rev", "sheet_id,rev,base_rev,tx_id,tx_json,created_at"),
    ("versions", "id", "id,sheet_id,rev,label,source,objects_json,created_at"),
    ("objects", "id", "id,sheet_id,start_byte,end_byte,kind,payload_json"),
    ("assets", "sha256", "sha256,mime,byte_len,original_name,created_at"),
    ("asset_refs", "sha256,owner_kind,owner_id,role", "sha256,owner_kind,owner_id,role"),
    ("glue_members", "chain_id,seq", "chain_id,group_id,sheet_id,seq"),
    ("trash", "entity_id", "entity_id,entity_kind,original_parent_id,original_order,batch_id,deleted_at"),
    ("keywords", "id", "id,scope_id,name,match_key,color,favorite"),
    ("sheet_goals", "sheet_id", "sheet_id,words,direction"),
    ("sheet_pins", "sheet_id", "sheet_id,group_id,slot"),
    ("sheet_keywords", "sheet_id,keyword_id", "sheet_id,keyword_id"),
    ("filters", "id", "id,parent_group_id,name,definition_json"),
)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(db):
    sha = hashlib.sha256()
    for table, key, columns in TABLES:
        for row in db.execute(f"SELECT {columns} FROM {table} ORDER BY {key}"):
            data = bytearray()
            for value in row:
                if value is None:
                    data.append(0)
                elif isinstance(value, int):
                    data += struct.pack("<Bq", 1, value)
                elif isinstance(value, str):
                    text = value.encode()
                    data += struct.pack("<BI", 2, len(text)) + text
                else:
                    raise ValueError("Unexpected vault field type")
            sha.update(struct.pack("<I", len(data)))
            sha.update(data)
        sha.update(bytes(4))
    return sha.hexdigest()


def system():
    if sys.platform == "darwin":
        return "macos"
    if sys.platform == "linux":
        for line in Path("/etc/os-release").read_text().splitlines():
            if line.startswith("ID="):
                return line[3:].strip('"').lower()
    return "other"


def omarchy_version():
    # Match bin/omarchy-version without running a script from the user's PATH.
    root = Path(os.environ.get("OMARCHY_PATH", Path.home() / ".local/share/omarchy"))
    if not root.is_absolute() or not (root / "bin/omarchy-version").is_file():
        return None
    with (root / "version").open(encoding="ascii") as stream:
        version = stream.read(65).strip()
    require(re.fullmatch(r"[0-9]+[.][0-9]+[.][0-9]+", version), "Cannot identify Omarchy version")
    return version


def platform_record():
    os_id = system()
    if os_id == "macos":
        translated = subprocess.check_output(
            ["/usr/sbin/sysctl", "-in", "sysctl.proc_translated"], text=True, timeout=8
        ).strip()
        require(translated in ("", "0"), "Use native Python and a native terminal without Rosetta")
    return {
        "system": os_id,
        "arch": platform.machine(),
        "omarchy_version": omarchy_version() if os_id in {"arch", "omarchy"} else None,
    }


def verify_platform(record, expected, target):
    os_id, cpu = record["system"], record["arch"]
    version = record["omarchy_version"]
    if expected == "macos":
        require(os_id == "macos" and cpu in {"arm64", "x86_64"}, "Expected a native Mac")
        triple = ("aarch64" if cpu == "arm64" else "x86_64") + "-apple-darwin"
    else:
        if expected == "omarchy":
            require(
                os_id in {"arch", "omarchy"}
                and isinstance(version, str)
                and re.fullmatch(r"[0-9]+[.][0-9]+[.][0-9]+", version),
                "Expected an installed Omarchy environment",
            )
        else:
            require(expected == os_id == "ubuntu", "Expected an Ubuntu host")
        require(cpu in {"x86_64", "aarch64"}, "Unsupported Linux architecture")
        triple = cpu + "-unknown-linux-gnu"
    require(target == triple, "Operating system or CPU does not match build target")


def binary_digest(writer):
    sha = hashlib.sha256()
    with writer.open("rb") as binary:
        for block in iter(lambda: binary.read(1 << 20), b""):
            sha.update(block)
    return sha.hexdigest()


def run(root, writer, *args, stdin=None):
    # Keep display/session variables for the GUI. Never copy a user's real
    # Sanxiu settings or a global rclone override into a trial profile.
    env = {k: v for k, v in os.environ.items() if not k.startswith(("SANXIU_", "WRITER_", "RCLONE_"))}
    for var, sub in (
        ("HOME", "home"),
        ("TMPDIR", "tmp"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_STATE_HOME", "state"),
    ):
        env[var] = str(root / sub)
    env.update(WRITER_DATA_DIR=str(root / "vault"))
    # A dev binary can print "daily" solely because of a runtime override.
    if args != ("--version",):
        env.update(SANXIU_PROFILE="daily")
    process = subprocess.run(
        [writer.resolve(strict=True), *args],
        cwd=root,
        env=env,
        input=stdin,
        text=True,
        capture_output=bool(args),
        check=True,
        timeout=120 if args else None,
    )
    return process.stdout


def identity(root, writer):
    executable = writer.resolve(strict=True)
    before = executable.stat()
    lines = run(root, executable, "--version").splitlines()
    require(len(lines) == 4, "Unexpected writer version")
    m = re.fullmatch(r"Sanxiu (\d+\.\d+\.\d+[\w.+-]*) · (daily|dev) · ([\w.-]+) · (debug|release)", lines[0])
    source = re.fullmatch(r"source ([a-f0-9]{64})", lines[1])
    build = re.fullmatch(r"build ([a-f0-9]{20}) · rustc .+", lines[2])
    require(
        m
        and source
        and build
        and re.fullmatch(r"schema \d+\.\.=\d+ \(write \d+\) · repository \d+\.\.=\d+", lines[3]),
        "Missing build information",
    )
    binary = binary_digest(executable)
    after = writer.stat()
    require(
        os.path.samestat(before, after) and before.st_ctime_ns == after.st_ctime_ns,
        "Binary changed during version check",
    )
    return {
        "version": m[1],
        "profile": m[2],
        "target": m[3],
        "mode": m[4],
        "source": source[1],
        "build": build[1],
        "formats": lines[3],
        "binary": binary,
        **platform_record(),
    }


def launch(root, writer):
    role, code = profile(root)
    exists = (root / "vault/library.sqlite").exists()
    require(role != "D" or exists, "Restore D first")
    if exists:
        with snapshot(root / "vault") as db:
            if role not in ("B", "C") or db.execute("SELECT 1 FROM sheets LIMIT 1").fetchone():
                check_marker(db, code)
    record = root / "last-open.json"
    require(not record.is_symlink(), "Unsafe launch record")
    record.unlink(missing_ok=True)
    before = identity(root, writer)
    run(root, writer)
    require(before == identity(root, writer), "Binary changed while the trial editor was running")
    with record.open("x") as out:
        json.dump({"version": before, "launch": secrets.token_hex(16)}, out)


def profile(root):
    require(
        root.is_dir() and not root.is_symlink() and root.stat().st_mode & 0o077 == 0,
        "Use a private trial directory",
    )
    for item in ["trial.json", "last-open.json", "vault", "config", "data", "cache", "state", "home", "tmp"]:
        require(not (root / item).is_symlink(), "Unsafe trial path")
    marker = json.loads((root / "trial.json").read_text())
    require(
        marker["role"] in [*PREVIEW, "D"] and re.fullmatch("[a-f0-9]{16}", marker["run"]),
        "Invalid trial marker",
    )
    return marker["role"], marker["run"]


@contextlib.contextmanager
def snapshot(vault):
    # WriterStore owns an exclusive flock on the directory inode. Do not
    # accept a mixture of two revisions if a desktop editor is still running.
    fd = os.open(vault, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        path = vault / "library.sqlite"
        require(
            path.is_file() and not path.is_symlink() and path.stat().st_nlink == 1,
            "Expected a regular trial database",
        )
        with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
            db.executescript("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")
            require(
                db.execute("SELECT value FROM schema_meta WHERE key='schema_version'").fetchone() == ("2",),
                "This trial supports schema 2",
            )
            yield db
    finally:
        os.close(fd)


def init(root, writer, role, code):
    require(re.fullmatch("[0-9a-f]{16}", code), "Use a shared 16-digit lowercase hex run code")
    root.mkdir(mode=0o700)
    for sub in ("config", "data", "cache", "state", "home", "tmp"):
        (root / sub).mkdir(mode=0o700)
    (root / "trial.json").write_text(json.dumps({"role": role, "run": code}))
    if role == "A":
        vault = root / "vault"
        run(root, writer, "restore-bundle", FIXTURE, vault)
        with snapshot(vault) as db:
            require(digest(db) == FIXTURE_DIGEST, "Wrong trial fixture or digest format")
        run(root, writer, "new-sheet", stdin="SANXIU-RUN-" + code)
    return dict(role=role, run=code, **identity(root, writer))


def check_marker(db, code):
    # Refuse the wrong library before reading arbitrary note bodies into Python.
    marker = "SANXIU-RUN-" + code
    require(
        db.execute(
            """SELECT 1 FROM sheets s JOIN checkpoints c
        ON s.id=c.sheet_id AND c.rev=s.head_rev WHERE s.deleted=0 AND s.id=? AND c.source=?""",
            (RECORD, RECORD),
        ).fetchone()
        and db.execute(
            """SELECT 1 FROM sheets s JOIN checkpoints c
        ON s.id=c.sheet_id AND c.rev=s.head_rev WHERE s.deleted=0 AND c.source=?""",
            (marker,),
        ).fetchone(),
        "Wrong trial or missing marker",
    )
    return marker


def inspect_trial(db, code, phase):
    marker = check_marker(db, code)
    after_delete = phase in ("fork", "archive", "moved", "restored", "continued")
    require(db.execute("SELECT count(*) FROM sheets").fetchone()[0] <= 9, "Unexpected trial notes")
    rows = db.execute("""SELECT s.id,c.source,s.deleted FROM sheets s JOIN checkpoints c
        ON s.id=c.sheet_id AND s.head_rev=c.rev""").fetchall()
    notes = {key: "".join(body.split()) for key, body, deleted in rows if not deleted}
    require(
        db.execute(
            """SELECT 1 FROM sheets s JOIN versions v ON s.id=v.sheet_id
        JOIN sheet_keywords sk ON sk.sheet_id=s.id JOIN keywords k ON k.id=sk.keyword_id
        JOIN asset_refs r ON r.owner_id=s.id AND r.owner_kind='sheet'
        WHERE s.id=? AND s.favorite=1 AND v.label='初稿' AND v.source=?
        AND k.name='试用' AND r.sha256=?""",
            (RECORD, RECORD, PAYLOAD),
        ).fetchone(),
        "Missing favorite, keyword, initial version or fixture attachment",
    )
    trash = {
        x[0]
        for x in db.execute("""SELECT s.id FROM sheets s JOIN trash t
        ON t.entity_id=s.id WHERE t.entity_kind='sheet' AND s.deleted=1""")
    }
    require("废纸篓" in trash, "Move the trial note 废纸篓 to Trash")
    deleted = {"废纸篓", "删改"} if after_delete else {"废纸篓"}
    require(
        trash == deleted and {key: body for key, body, dead in rows if dead} == {k: k for k in deleted},
        "Unexpected trash contents",
    )
    # Only the prescribed edits belong in a shareable trial report. Do not
    # hash unrelated live or trashed notes, even when the marker is present.
    expected = [RECORD, marker]
    tokens = ["接力"]
    if phase == "joined":
        expected.append("双改")
    else:
        require("B0" in notes.get("接力", ""), "Missing B0")
        tokens.append("B0")
        expected.extend(["DUAL-A双改", "DUAL-B双改"])
        require(notes.get("双改") in ("DUAL-A双改", "DUAL-B双改"), "Missing original 双改")
    if phase == "turns" or after_delete:
        tokens.extend(["A1", "B1", "C1"])
    if phase == "moved":
        tokens.append("MOVE-C")
    if phase == "continued":
        tokens.append("OFFLINE-D")
    handoff = notes.get("接力", "")
    matches = re.findall("|".join(tokens), handoff)
    require(
        sorted(matches) == sorted(tokens) and "".join(matches) == handoff,
        "Unexpected or missing handoff text",
    )
    expected.extend([handoff, "EDIT-C删改" if after_delete else "删改"])
    if phase == "fork":
        require(re.fullmatch("HEAD-[ABC]三头", notes.get("三头", "")), "Invalid trial branch")
        expected.append(notes["三头"])
    else:
        expected.append("HEAD-B三头" if after_delete else "三头")
    require(
        sorted(notes.values()) == sorted(expected)
        and len(rows) == db.execute("SELECT count(*) FROM sheets").fetchone()[0],
        "Unexpected trial notes or text",
    )
    counts = {
        t: db.execute(f"SELECT count(*) FROM {t}").fetchone()[0]
        for t in ("sheets", "assets", "versions", "changes", "trash", "sheet_keywords")
    }
    require(
        counts["assets"] == 1
        and counts["sheet_keywords"] == 1
        and counts["versions"] == 1 + (phase != "joined") + after_delete,
        "Unexpected attachment, label or version history",
    )
    (local_id,) = db.execute("SELECT value FROM schema_meta WHERE key='local_id'").fetchone()
    tag = hashlib.sha256((code + local_id).encode()).hexdigest()[:16]
    return {"digest": digest(db), "counts": counts, "vault_tag": tag}


def allocated(path):
    seen = set()
    size = 0
    for file in path.rglob("*"):
        require(not file.is_symlink(), "Unexpected link inside trial vault")
        if file.is_file():
            info = file.stat()
            key = info.st_dev, info.st_ino
            if key not in seen:
                seen.add(key)
                size += info.st_blocks * 512
    return size


def capture(root, writer, phase):
    role, code = profile(root)
    require(role in ROLES[phase], "Wrong role for this phase")
    vault = root / "vault"
    with snapshot(vault) as db:
        result = inspect_trial(db, code, phase)
        verified = run(root, writer, "verify-vault", vault)
        require(verified.strip() == "Verified · 1 assets", "Unexpected asset count")
        prefs = vault / "preferences.json"
        if role != "D":
            require(
                not prefs.is_symlink()
                and prefs.is_file()
                and json.loads(prefs.read_text()).get("preview_lines") == PREVIEW[role],
                f"Set local preview lines to {PREVIEW[role]} on {role}",
            )
        elif phase == "restored":
            require(
                not prefs.exists() and not db.execute("SELECT 1 FROM workspace_state").fetchone(),
                "Fresh restore should have no inherited preferences or workspace",
            )
        meta = identity(root, writer)
        opened = root / "last-open.json"
        event = json.loads(opened.read_text()) if opened.exists() else {}
        require(not event or meta == event["version"], "The writer differs from the last GUI launch")
        return dict(
            format=2,
            launch=event.get("launch"),
            role=role,
            run=code,
            phase=phase,
            **meta,
            **result,
            allocated_bytes=allocated(vault),
            free_bytes=shutil.disk_usage(vault).free,
        )


def restore(root, writer, archive):
    role, code = profile(root)
    require(role == "D" and not (root / "vault").exists(), "Use a fresh D profile")
    namespace = hashlib.sha256(code.encode()).hexdigest()[:16]
    bundles = list(archive.glob("*.bundle"))
    require(
        bundles and all(f.name.startswith(f"01-{namespace}-") for f in bundles),
        "Expected a dedicated trial archive for this run",
    )
    run(root, writer, "verify-archive", archive)
    listing = run(root, writer, "verify-repository", archive, code)
    heads, children = [], {}
    for row in listing.splitlines():
        name = row.split()[-1]
        require(re.fullmatch(r"01-[a-f0-9-]+[.]bundle", name), "Unexpected repository format")
        if row.startswith("HEAD "):
            heads.append(name)
        parents = name.split("-")[-5]
        if len(parents) == 32:
            children.setdefault(parents, []).append(name)
    require(len(heads) == 1, "Resolve the trial to one head before archiving")
    # Sequential publications are not evidence of three-way concurrency.
    # Restore all three children of a single parent and inspect their notes.
    for siblings in children.values():
        if len(siblings) != 3:
            continue
        labels = set()
        for name in siblings:
            with tempfile.TemporaryDirectory(dir=root / "tmp") as work:
                target = Path(work) / "vault"
                run(root, writer, "restore-bundle", archive / name, target)
                with snapshot(target) as db:
                    inspect_trial(db, code, "fork")
                    (text,) = db.execute("""SELECT c.source FROM checkpoints c JOIN sheets s
                        ON c.sheet_id=s.id AND c.rev=s.head_rev WHERE s.id='三头' AND s.deleted=0""").fetchone()
                    markers = set(re.findall("HEAD-([ABC])", text))
                    if len(markers) == 1:
                        labels.update(markers)
        if labels == set("ABC"):
            break
    else:
        raise ValueError("Missing three concurrent HEAD-A/B/C edits from the same parent")
    run(root, writer, "restore-bundle", archive / heads[0], root / "vault")
    return dict(verified_forks=3, **capture(root, writer, "restored"))


def compare(reports, full=None):
    require(reports, "No reports")
    phases, tags, hosts = {}, {}, {}
    baseline, candidate = {}, {}
    launches = set()
    for r in reports:
        phase, role, code = r["phase"], r["role"], r["run"]
        require(
            r["format"] == 2
            and role in [*PREVIEW, "D"]
            and role in ROLES[phase]
            and code == reports[0]["run"]
            and re.fullmatch("[a-f0-9]{16}", code),
            "Invalid report or mixed trials",
        )
        for key, length in (("source", 64), ("digest", 64), ("vault_tag", 16), ("build", 20), ("binary", 64)):
            require(re.fullmatch(f"[a-f0-9]{{{length}}}", r[key]), f"Invalid {key}")
        require(
            isinstance(r["counts"], dict)
            and r["counts"].keys() == {"sheets", "assets", "versions", "changes", "trash", "sheet_keywords"}
            and all(type(n) is int and n >= 0 for n in r["counts"].values())
            and all(r["counts"][k] for k in ("sheets", "assets", "versions", "trash", "sheet_keywords"))
            and r["allocated_bytes"] > 0
            and r["free_bytes"] >= 0,
            "Missing trial data",
        )
        require(tags.setdefault(role, r["vault_tag"]) == r["vault_tag"], "Vault changed mid-trial")
        host = tuple(r[k] for k in ("system", "arch", "target", "omarchy_version"))
        require(hosts.setdefault(role, host) == host, "Platform changed mid-trial")
        # The two-device run returns to the exact upgrade before the Mac joins.
        # Keep both identities per role, regardless of report input order.
        builds = baseline if phase in BASELINE_PHASES else candidate
        build = {k: r[k] for k in ("build", "source", "version", "binary", "formats", "profile", "mode")}
        require(builds.setdefault(role, build) == build, f"Unexpected build change for {role} at {phase}")
        group = phases.setdefault(phase, {})
        require(role not in group, "Duplicate role")
        group[role] = r
        if full:
            expected = {"A": "ubuntu", "B": "omarchy", "C": "macos"}.get(role)
            if expected is None:
                expected = "omarchy" if r["system"] == "arch" else r["system"]
            verify_platform(r, expected, r["target"])
            require(r["mode"] == "release" and r["profile"] == "daily", "Expected a daily release")
            if phase != "restored":
                token = r["launch"]
                require(
                    isinstance(token, str) and re.fullmatch("[a-f0-9]{32}", token) and token not in launches,
                    "Missing or reused GUI launch",
                )
                launches.add(token)
    require(len(tags) == len(set(tags.values())), "Multiple roles share a local vault identity")
    for phase, group in phases.items():
        require(set(group) == set(ROLES[phase]), f"Missing roles for {phase}")
        for key in ("source", "version", "mode", "profile", "formats", "digest", "counts"):
            require(
                all(r[key] == next(iter(group.values()))[key] for r in group.values()),
                f"{phase} disagrees on {key}",
            )
    if full:
        expected = set(ROLES) if full == "three" else TWO_DEVICE_PHASES
        require(set(phases) == expected, f"Expected phases {sorted(expected)}")
        if full == "three":
            require(
                any(hosts["D"] == hosts[k] and candidate["D"] == candidate[k] for k in "ABC"),
                "Recover on one of the trial platforms with its upgraded build",
            )
            require(phases["restored"]["D"].get("verified_forks") == 3, "Missing three-way archive proof")
    for group, name in ((baseline, "baseline"), (candidate, "candidate")):
        require(len({build["source"] for build in group.values()}) <= 1, f"Mixed {name} source versions")
    if {"dual", "upgrade", "rollback"} <= phases.keys():
        for role in "AB":
            old, new, back = (phases[p][role] for p in ("dual", "upgrade", "rollback"))
            require(old["digest"] == new["digest"] == back["digest"], "Upgrade changed durable data")
            if "reapply" in phases:
                require(
                    phases["reapply"][role]["digest"] == old["digest"],
                    "Reapplying the upgrade changed durable data",
                )
            require(
                old["build"] != new["build"]
                and old["source"] != new["source"]
                and old["binary"] != new["binary"]
                and old["build"] == back["build"],
                "Expected old → new → old",
            )
    if {"archive", "restored"} <= phases.keys():
        require(
            phases["archive"]["A"]["digest"] == phases["restored"]["D"]["digest"],
            "Recovery does not match the archived checkpoint",
        )
    for before, after in (
        ("joined", "dual"),
        ("reapply", "turns"),
        ("turns", "archive"),
        ("archive", "moved"),
    ):
        if before in phases and after in phases:
            require(
                phases[before]["A"]["digest"] != phases[after]["A"]["digest"],
                f"No new data between {before} and {after}",
            )
    if {"restored", "continued"} <= phases.keys():
        require(
            phases["continued"]["D"]["digest"] != phases["restored"]["D"]["digest"], "Offline edit missing"
        )
    summary = {}
    for phase, group in phases.items():
        first = next(iter(group.values()))
        summary[phase] = {k: first[k] for k in ("digest", "counts", "source")}
        summary[phase]["devices"] = {
            role: {k: r[k] for k in ("system", "arch", "build", "allocated_bytes", "free_bytes")}
            for role, r in group.items()
        }
    return summary


def save_report(output, text):
    # Publish complete reports only. An existing file or dangling link wins
    # even if a second capture was started concurrently.
    with tempfile.NamedTemporaryFile(mode="w", dir=output.parent, encoding="utf-8") as stage:
        stage.write(text + "\n")
        stage.flush()
        os.fsync(stage.fileno())
        os.link(stage.name, output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    for name in ("init", "open", "capture", "restore"):
        sub = commands.add_parser(name)
        sub.add_argument("root", type=Path)
        sub.add_argument("--writer", required=True, type=Path)
        if name in ("capture", "restore"):
            sub.add_argument(
                "--output", type=Path, help="Write a new, private report without replacing old results"
            )
        if name == "init":
            sub.add_argument("role", choices=list("ABCD"))
            sub.add_argument("run")
        elif name == "capture":
            sub.add_argument("phase", choices=list(ROLES))
        elif name == "restore":
            sub.add_argument("archive", type=Path)
    sub = commands.add_parser("compare")
    sub.add_argument("reports", nargs="+", type=Path)
    sub.add_argument("--full", choices=["two", "three"], help="Require all field phases and native platforms")
    args = parser.parse_args()
    output = getattr(args, "output", None)
    if output is not None:
        require(
            not os.path.lexists(output)
            and output.parent.is_dir()
            and not output.parent.resolve().is_relative_to(args.root.resolve()),
            "Use a new report path outside the trial profile",
        )
    if args.action == "compare":
        result = compare([json.loads(p.read_text()) for p in args.reports], args.full)
    else:
        root = args.root.absolute()
        if args.action == "init":
            result = init(root, args.writer, args.role, args.run)
        elif args.action == "capture":
            result = capture(root, args.writer, args.phase)
        else:
            if args.action == "restore":
                result = restore(root, args.writer, args.archive.resolve(strict=True))
            else:
                launch(root, args.writer)
                return
    text = json.dumps(result, indent=2, sort_keys=True)
    if output is None:
        print(text)
    else:
        save_report(output, text)


if __name__ == "__main__":
    try:
        main()
    except (
        ValueError,
        OSError,
        IndexError,
        KeyError,
        TypeError,
        sqlite3.Error,
        subprocess.SubprocessError,
    ) as error:
        sys.exit(f"Trial failed: {error}")
