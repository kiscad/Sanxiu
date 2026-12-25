#!/usr/bin/env python3
"""Offline reader for Sanxiu file libraries. Python 3.9+ on Linux/macOS, stdlib only."""

import argparse
import fcntl
import hashlib
import json
import os
import re
import stat
import sys
import uuid
from collections import defaultdict
from contextlib import contextmanager
from pathlib import Path

MAX_JSON = 64 << 20
MAX_DEPTH = 16
NO_REF = object()  # Explicit null in a manifest is never a missing optional argument.
DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
PARTS = {"directory", "relations", "media", "history"}
WARNING = "私密原稿包，可能含批注、已标记删除的内容和附件。请勿作为成稿公开分享。"
GUIDE = f"""散修单篇原稿包 v1

{WARNING}
note.json 为 UTF-8 JSON。source 是完整原文，objects 按原顺序记录对象。
start、end 是所属文本的 UTF-8 字节区间，包含起点，不包含终点。
脚注 body 和批注 note 有自己的 source 与 objects。表格 is_placeholder 表示占位文字。
bound 指向 assets/摘要前两位/完整摘要，unbound 只是文字中的地址，不授权读取。
PACK.json 记录该稿的元数据、标签、资源、文件校验和与笔记链接依赖。
不包含链接目标、其他笔记、历史、剪藏资料、完整目录或恢复授权。
SHA256SUMS 用于检查包内文件损坏，不提供作者身份证明。请离线妥善保管。
""".encode()


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def canonical(obj):
    return json.dumps(
        obj, sort_keys=True, ensure_ascii=False, separators=(",", ":"), allow_nan=False
    ).encode()


def unique(pairs):
    result = {}
    for k, v in pairs:
        require(k not in result, "duplicate JSON key")
        result[k] = v
    return result


def reject_number(_):
    raise ValueError("non-integer JSON number")


def parse(data):
    obj = json.loads(
        data.decode("utf-8"),
        object_pairs_hook=unique,
        parse_float=reject_number,
        parse_constant=reject_number,
    )
    # Reject unpaired surrogate escapes, even in fields this reader does not use.
    canonical(obj)
    return obj


def integer(n):
    return type(n) is int and -(1 << 63) <= n < 1 << 63


def key(s):
    return isinstance(s, str) and bool(s)


def valid_hash(s):
    return isinstance(s, str) and re.fullmatch("[0-9a-f]{64}", s)


def require_format(obj, kind=None):
    require(integer(obj["format"]) and obj["format"] == 1, "unsupported format")
    if kind is not None:
        require(obj["kind"] == kind, "unexpected kind")
    require(obj.get("required", []) == [], "unsupported required capability")


def ref_for(path, data):
    return {"path": path, "sha256": digest(data), "byte_len": len(data)}


def check_ref(ref, expected):
    require(valid_hash(ref["sha256"]), "invalid file digest")
    require(ref["path"] == expected, "unexpected file path")
    require(integer(ref["byte_len"]) and ref["byte_len"] >= 0, "invalid file size")
    return expected


def asset_path(sha, base="assets"):
    require(valid_hash(sha), "invalid resource digest")
    return f"{base}/{sha[:2]}/{sha}"


def bucket(note_id):
    return digest(note_id.encode())[:2]


def note_path(row, history=False):
    group, owner = ("history", row["sheet_id"]) if history else ("notes", row["id"])
    return f"{group}/{bucket(owner)}/{row['file']['sha256']}.note.json"


@contextmanager
def directory(path, parent=None):
    fd = os.open(path, DIRECTORY, dir_fd=parent)
    try:
        yield fd
    finally:
        os.close(fd)


@contextmanager
def pinned(path, package):
    with directory(path) as root:
        if package:
            yield root
        else:
            # The Rust collector takes LOCK_EX on this same directory inode.
            with directory("manifests", root) as guard:
                fcntl.flock(guard, fcntl.LOCK_SH)
                yield root


@contextmanager
def parent_for(root, path, create=False):
    # Only relative, generated paths. Never use IDs, titles or an attachment name.
    parts = path.split("/")
    require(
        all(p not in ("", ".", "..") and "\\" not in p for p in parts), "unsafe path"
    )
    fd = os.dup(root)
    try:
        for part in parts[:-1]:
            if create:
                try:
                    os.mkdir(part, 0o700, dir_fd=fd)
                except FileExistsError:
                    pass
            child = os.open(part, DIRECTORY, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd, parts[-1]
    finally:
        os.close(fd)


def read_file(root, path, ref=NO_REF, *, blob=False, output=None):
    """Read metadata or stream a verified blob. Do not follow links or block on FIFOs."""
    if ref is not NO_REF:
        check_ref(ref, path)
    with parent_for(root, path) as (parent, name):
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(fd, "rb") as source:
            meta = os.fstat(fd)
            require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1, "unsafe file")
            if ref is not NO_REF:
                require(meta.st_size == ref["byte_len"], f"wrong length at {path}")
            require(blob or meta.st_size <= MAX_JSON, f"oversized metadata at {path}")
            sha = hashlib.sha256()
            data = bytearray()
            left = meta.st_size
            while left:
                block = source.read(min(left, 1 << 20))
                require(block, f"short read at {path}")
                left -= len(block)
                sha.update(block)
                if output is not None:
                    output.write(block)
                if not blob:
                    data.extend(block)
            require(not source.read(1), f"file changed at {path}")
            if ref is not NO_REF:
                require(sha.hexdigest() == ref["sha256"], f"digest mismatch at {path}")
            return bytes(data)


def load(root, path, ref=NO_REF):
    return parse(read_file(root, path, ref))


def validate_objects(doc, bound, depth=0):
    require(depth <= MAX_DEPTH, "object nesting exceeds 16")
    source = doc["source"].encode()
    objects = doc["objects"]
    index(objects)
    for i, obj in enumerate(objects):
        start, end = obj["start"], obj["end"]
        require(
            integer(start)
            and integer(end)
            and 0 <= start <= end <= len(source)
            and all(p == len(source) or source[p] & 0xC0 != 0x80 for p in (start, end)),
            f"invalid UTF-8 byte range at depth {depth}, object {i}",
        )
        kind = obj["kind"]
        require(isinstance(kind, dict) and len(kind) == 1, "invalid object kind")
        tag, body = next(iter(kind.items()))
        if tag in ("Annotation", "Footnote"):
            validate_objects(
                body["note" if tag == "Annotation" else "body"], bound, depth + 1
            )
        elif tag == "Table":
            rows = body["rows"]
            require(
                isinstance(body["caption"], str)
                and isinstance(rows, list)
                and rows
                and rows[0],
                "invalid table",
            )
            for row in rows:
                require(
                    isinstance(row, list) and len(row) == len(rows[0]), "uneven table"
                )
                for cell in row:
                    require(
                        isinstance(cell["text"], str)
                        and type(cell["is_placeholder"]) is bool,
                        "invalid table cell",
                    )
        elif tag == "Image":
            require(
                isinstance(body["caption"], str)
                and (body["asset"] is None or body["asset"] in bound),
                "unbound image",
            )
        elif tag == "Video":
            require(
                all(isinstance(body[k], str) for k in ("url", "caption")),
                "invalid video",
            )
        elif tag == "Link":
            require(
                isinstance(body["fallback_label"], str)
                and all(
                    body[k] is None or isinstance(body[k], str)
                    for k in ("target_heading", "url")
                ),
                "invalid link",
            )
        elif tag == "Equation":
            require(
                isinstance(body["latex"], str) and type(body["is_block"]) is bool,
                "invalid equation",
            )
        else:
            raise ValueError(f"unknown object at depth {depth}, object {i}")


def validate_note(doc, row=None, history=False):
    require_format(doc, "sanxiu-note")
    require(doc["required"] == [] and doc["markup"] == "xl-v1", "unsupported note")
    require(
        key(doc["id"])
        and integer(doc["created_at"])
        and integer(doc["revision"])
        and doc["revision"] >= 0,
        "invalid identity",
    )
    checksum = {k: v for k, v in doc.items() if k != "content_sha256"}
    require(
        digest(canonical(checksum)) == doc["content_sha256"], "note checksum mismatch"
    )
    for field in ("bound", "unbound"):
        a = doc[field]
        require(
            isinstance(a, list) and all(map(valid_hash, a)) and len(a) == len(set(a)),
            "invalid binding",
        )
    bound = set(doc["bound"])
    require(bound.isdisjoint(doc["unbound"]), "contradictory bindings")
    require(
        isinstance(doc["links"], list) and all(map(key, doc["links"])), "invalid links"
    )
    validate_objects(doc, bound)
    if row is not None:
        require(
            doc["id"] == row["sheet_id" if history else "id"]
            and doc["revision"] == row["rev" if history else "head_rev"],
            "note mismatch",
        )
        if not history:
            require(
                doc["created_at"] == row["created_at"]
                and doc["markup"] == row["markup"],
                "metadata mismatch",
            )
    return doc


def index(rows, by="id"):
    require(isinstance(rows, list), "expected row array")
    out = {}
    for row in rows:
        value = row[by]
        require(key(value) and value not in out, "missing or duplicate identity")
        out[value] = row
    return out


def manifest(root, ref):
    return load(root, f"manifests/{ref['sha256']}.json", ref)


def headers(root):
    reserved = {"format", "current", "previous", "library.sqlite", "pack.json"}
    for name in os.listdir(root):
        if name.lower() in reserved:
            require(
                name in {"FORMAT", "CURRENT", "PREVIOUS", "library.sqlite"},
                "mixed format markers",
            )
        require(
            not name.lower().startswith("library.sqlite-"), "unexpected SQLite journal"
        )
    if "library.sqlite" in os.listdir(root):
        with directory("library.sqlite", root) as guard:
            require(not os.listdir(guard), "mixed legacy and file library")
    fmt = load(root, "FORMAT")
    require_format(fmt, "sanxiu-library")
    require(
        integer(fmt["min_reader"])
        and fmt["min_reader"] == 1
        and integer(fmt["min_writer"])
        and fmt["min_writer"] >= 1
        and fmt["required"] == [],
        "unsupported reader",
    )
    require(uuid.UUID(fmt["library_id"]).int, "invalid library identity")
    current = load(root, "CURRENT")
    require_format(current)
    head = manifest(root, current["root"])
    require_format(head)
    require(
        fmt["library_id"] == current["library_id"] == head["library_id"]
        and integer(current["sequence"])
        and integer(head["sequence"])
        and current["sequence"] == head["sequence"] >= 1,
        "inconsistent CURRENT",
    )
    parts = head["parts"]
    require(
        PARTS.issubset(parts)
        and all(re.fullmatch("notes-[a-f0-9]{2}", k) for k in parts.keys() - PARTS),
        "missing or unknown part",
    )
    return head


def note_rows(root, name, ref):
    rows = manifest(root, ref)
    require(
        isinstance(rows, list)
        and rows
        and all(name == "notes-" + bucket(row["id"]) for row in rows),
        "wrong note bucket",
    )
    return rows


def read_note(root, row, history=False):
    path = note_path(row, history)
    try:
        return validate_note(load(root, path, row["file"]), row, history)
    except (ValueError, TypeError, AttributeError, KeyError) as exc:
        raise ValueError(f"{path}: {exc}") from exc


def selected(root, note_id):
    parts = headers(root)["parts"]
    name = "notes-" + bucket(note_id)
    require(name in parts, "note not found")
    rows = index(note_rows(root, name, parts[name]))
    require(note_id in rows, "note not found")
    row = rows[note_id]
    return row, read_note(root, row), parts


def check_relations(data, notes):
    directory_data, relations = data["directory"], data["relations"]
    spaces = index(directory_data["spaces"])
    groups = index(directory_data["nodes"])
    require(
        {"notes", "projects"} <= spaces.keys() and "inbox" in groups,
        "missing library root",
    )
    visited = set()
    for group in groups:
        chain = set()
        while group is not None and group not in visited:
            require(group in groups and group not in chain, "broken group hierarchy")
            chain.add(group)
            require(groups[group]["space_id"] in spaces, "missing space")
            group = groups[group]["parent_id"]
        visited.update(chain)
    for row in notes.values():
        require(row["group_id"] in groups, "missing note group")
        require(
            integer(row["deleted"]) and row["deleted"] in (0, 1),
            "invalid deletion state",
        )
    for rows in (directory_data["nodes"], data["notes"], data["history"]):
        keys = [row["order_key"] for row in rows]
        require(
            all(map(integer, keys)) and len(keys) == len(set(keys)), "invalid order"
        )
    index(data["history"])
    keywords = index(relations["keywords"])
    seen_tags = set()
    for row in relations["sheet_keywords"]:
        pair = (row["sheet_id"], row["keyword_id"])
        require(
            pair[0] in notes and pair[1] in keywords and pair not in seen_tags,
            "invalid tag",
        )
        seen_tags.add(pair)
    for row in index(relations["sheet_goals"], "sheet_id").values():
        require(
            row["sheet_id"] in notes
            and integer(row["words"])
            and row["words"] > 0
            and row["direction"] in ("at_least", "about", "at_most"),
            "invalid goal",
        )
    for row in index(relations["filters"]).values():
        require(
            row["parent_group_id"] is None or row["parent_group_id"] in groups,
            "missing filter group",
        )
    for table, fields in (
        ("sheet_pins", ("group_id", "slot")),
        ("glue_members", ("chain_id", "seq")),
    ):
        occupied = set()
        for row in index(relations[table], "sheet_id").values():
            owner = row["sheet_id"]
            loc = tuple(row[k] for k in fields)
            require(
                owner in notes
                and notes[owner]["group_id"] == row["group_id"]
                and not notes[owner]["deleted"]
                and loc not in occupied,
                "invalid pin or glue",
            )
            if table == "sheet_pins":
                require(
                    integer(row["slot"]) and 1 <= row["slot"] <= 3, "invalid pin slot"
                )
            occupied.add(loc)
    chains = defaultdict(list)
    for member in relations["glue_members"]:
        require(
            key(member["chain_id"]) and integer(member["seq"]), "invalid glue member"
        )
        chains[member["chain_id"]].append(member)
    for rows in chains.values():
        require(
            len(rows) >= 2
            and len({row["group_id"] for row in rows}) == 1
            and sorted(row["seq"] for row in rows) == list(range(len(rows))),
            "invalid glue order",
        )
    trash = index(directory_data["trash"], "entity_id")
    require(
        trash.keys() == {k for k, note in notes.items() if note["deleted"]}
        and all(row["entity_kind"] == "sheet" for row in trash.values()),
        "inconsistent trash entries",
    )


def check_resources(root, head, assets):
    # A capture catalog is a sealed blob here. No SQLite bindings are needed.
    local = head["local"]
    state = (
        load(root, "local/state.json", local)
        if local["path"] == "local/state.json"
        else manifest(root, local)
    )
    if head["sequence"] > 1 or "journal" in head:
        journal = manifest(root, head["journal"])
        require_format(journal, "sanxiu-receipts")
        require(
            journal["instance"] == state["instance_id"]
            and journal["last_sequence"]
            == (0 if head["sequence"] == 1 else head["sequence"]),
            "wrong receipt generation",
        )
        for page in journal["pages"]:
            entries = load(root, f"receipts/{page['sha256']}.json", page)
            require(
                isinstance(entries, list) and 1 <= len(entries) <= 64, "bad receipts"
            )
    load(root, "local/migration.json", head["report"])
    resources = state["resources"]
    require(
        state["instance_id"] != head["library_id"]
        and uuid.UUID(state["instance_id"]).int
        and state["instance_id"] == resources["instance_id"],
        "local identity mismatch",
    )
    require(isinstance(state["workspace_state"], list), "invalid workspace")
    files = index(resources["files"], "path")
    for sha, row in assets.items():
        path = asset_path(sha)
        require(
            path in files
            and files[path]["sha256"] == sha
            and files[path]["byte_len"] == row["byte_len"],
            f"missing binding at {path}",
        )
        read_file(root, path, files.pop(path), blob=True)
    require(
        integer(resources["asset_count"]) and resources["asset_count"] == len(assets),
        "asset count mismatch",
    )
    catalog = "capture-v1/catalog.sqlite"
    require(
        resources["capture_present"] is (catalog in files), "capture presence mismatch"
    )
    if catalog in files:
        read_file(root, catalog, files.pop(catalog), blob=True)
    require(
        integer(resources["capture_image_count"])
        and len(files) == resources["capture_image_count"]
        and (not files or resources["capture_present"]),
        "capture image count mismatch",
    )
    for ref in files.values():
        read_file(root, asset_path(ref["sha256"], "capture-v1/blobs"), ref, blob=True)


def verify(root, comparison=None):
    head = headers(root)
    parts = head["parts"]
    data = {name: manifest(root, parts[name]) for name in PARTS}
    data["notes"] = sorted(
        (
            row
            for name in parts.keys() - PARTS
            for row in note_rows(root, name, parts[name])
        ),
        key=lambda row: row["id"],
    )
    notes = index(data["notes"])
    check_relations(data, notes)
    assets = index(data["media"]["assets"], "sha256")
    current = defaultdict(set)
    all_refs = defaultdict(set)
    for ref in data["media"]["asset_refs"]:
        owner, sha = ref["owner_id"], ref["sha256"]
        require(
            ref["owner_kind"] == "sheet"
            and owner in notes
            and sha in assets
            and key(ref["role"]),
            "invalid attachment owner",
        )
        all_refs[owner].add(sha)
        if ref["role"] != "history":
            current[owner].add(sha)
    logical = dict(data)
    for part in ("notes", "history"):
        logical[part] = []
        for row in data[part]:
            doc = read_note(root, row, part == "history")
            owner = doc["id"]
            if part == "history":
                require(
                    owner in notes
                    and notes[owner]["created_at"] == doc["created_at"]
                    and set(doc["bound"]) <= all_refs[owner],
                    "wrong version owner or binding",
                )
            else:
                require(
                    set(doc["bound"]) == current[owner].difference(doc["unbound"]),
                    "wrong note bindings",
                )
            logical[part].append({**row, "file": doc["content_sha256"]})
    require(
        digest(canonical(logical)) == head["logical_sha256"],
        "logical checksum mismatch",
    )
    check_resources(root, head, assets)
    if comparison is not None:
        return compare(logical, head["logical_sha256"], comparison)
    return data


def compare(logical, checksum, source):
    # Recompute from verified note files and references. Never trust two reports
    # to establish the state of the exported library.
    with directory(source.parent) as parent:
        report = load(parent, source.name)
    inventory = report["inventory"]
    require(
        valid_hash(report["logical_sha256"]) and inventory.keys() == logical.keys(),
        "invalid source inventory",
    )
    changes = []
    for section, rows in sorted(logical.items()):
        expected = inventory[section]
        require(
            isinstance(expected, dict) and all(map(valid_hash, expected.values())),
            "invalid inventory digest",
        )
        if section in ("notes", "history"):
            require(all(map(valid_hash, expected)), "invalid inventory identifier")
            actual = {
                digest(row["id"].encode()): digest(canonical(row)) for row in rows
            }
        else:
            actual = {
                table: digest(canonical(table_rows))
                for table, table_rows in rows.items()
            }
        for item in sorted(expected.keys() | actual.keys()):
            if expected.get(item) == actual.get(item):
                continue
            status = (
                "missing"
                if item not in actual
                else "added"
                if item not in expected
                else "changed"
            )
            # Only publish validated digests, never strings from the supplied report.
            identifier = (
                item if section in ("notes", "history") else digest(item.encode())
            )
            changes.append({"section": section, "id": identifier, "status": status})
    if report["logical_sha256"] != checksum:
        changes.append({"section": "logical_sha256", "status": "changed"})
    if changes:
        sys.stderr.buffer.write(
            canonical({"differences": len(changes), "items": changes}) + b"\n"
        )
        raise SystemExit(1)
    return {"differences": 0, "logical_sha256": checksum}


def write_new(root, path, data=None, *, source=None, ref=None):
    with parent_for(root, path, create=True) as (parent, name):
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        with os.fdopen(os.open(name, flags, 0o600, dir_fd=parent), "wb") as output:
            if source is None:
                output.write(data)
            else:
                read_file(source, path, ref, blob=True, output=output)
            output.flush()
            os.fsync(output.fileno())
        os.fsync(parent)


def pack(root, note_id, dest):
    row, doc, parts = selected(root, note_id)
    media = manifest(root, parts["media"])
    relations = manifest(root, parts["relations"])
    keywords = index(relations["keywords"])
    tags = [
        keywords[r["keyword_id"]]
        for r in relations["sheet_keywords"]
        if r["sheet_id"] == note_id
    ]
    # Do not carry a previous revision's attachment or another note sharing the same file.
    refs = [
        r
        for r in media["asset_refs"]
        if r["owner_id"] == note_id
        and r["owner_kind"] == "sheet"
        and r["role"] != "history"
        and r["sha256"] not in doc["unbound"]
    ]
    require({r["sha256"] for r in refs} == set(doc["bound"]), "missing note bindings")
    assets = index(media["assets"], "sha256")
    raw = read_file(root, note_path(row), row["file"])
    metadata = {
        "kind": "sanxiu-pack",
        "format": 1,
        "required": [],
        "warning": WARNING,
        "note": {**row, "file": ref_for("note.json", raw)},
        "links": doc["links"],
        "tags": tags,
        "asset_refs": refs,
        "assets": [assets[sha] for sha in doc["bound"]],
    }
    files = {"note.json": raw, "README.txt": GUIDE, "PACK.json": canonical(metadata)}
    require(len(files["PACK.json"]) <= MAX_JSON, "package metadata too large")
    checksums = {path: digest(blob) for path, blob in files.items()}
    # Fail on an existing destination, even an empty directory. Do not delete
    # or reuse a partial result. SHA256SUMS is always the final file.
    with directory(dest.parent) as parent:
        require(
            not os.path.samestat(os.fstat(root), os.fstat(parent)),
            "destination inside library",
        )
        os.mkdir(dest.name, 0o700, dir_fd=parent)
        with directory(dest.name, parent) as target:
            for name, data in files.items():
                write_new(target, name, data)
            for sha in doc["bound"]:
                path = asset_path(sha)
                ref = {"path": path, "sha256": sha, "byte_len": assets[sha]["byte_len"]}
                write_new(target, path, source=root, ref=ref)
                checksums[path] = sha
            write_new(target, "SHA256SUMS", checksum_list(checksums))
            result = verify_pack(target)
        os.fsync(parent)
        return result


def checksum_list(checksums):
    return "".join(
        f"{sha}  {path}\n" for path, sha in sorted(checksums.items())
    ).encode()


def verify_pack(root):
    files = {
        path: read_file(root, path) for path in ("note.json", "PACK.json", "README.txt")
    }
    metadata = parse(files["PACK.json"])
    require_format(metadata, "sanxiu-pack")
    require(
        metadata["warning"] == WARNING and files["README.txt"] == GUIDE,
        "missing privacy notice",
    )
    row = metadata["note"]
    require(
        row["file"] == ref_for("note.json", files["note.json"]), "pack note mismatch"
    )
    doc = validate_note(parse(files["note.json"]), row)
    index(metadata["tags"])
    require(doc["links"] == metadata["links"], "pack links mismatch")
    bound = set(doc["bound"])
    assets = index(metadata["assets"], "sha256")
    refs = metadata["asset_refs"]
    require(
        bound == assets.keys() == {r["sha256"] for r in refs}, "pack binding mismatch"
    )
    require(
        all(
            r["owner_id"] == doc["id"]
            and r["owner_kind"] == "sheet"
            and key(r["role"])
            and r["role"] != "history"
            for r in refs
        ),
        "foreign binding",
    )
    checksums = {name: digest(data) for name, data in files.items()}
    for sha, asset in assets.items():
        path = asset_path(sha)
        ref = {"path": path, "sha256": sha, "byte_len": asset["byte_len"]}
        read_file(root, path, ref, blob=True)
        checksums[path] = sha
    require(
        read_file(root, "SHA256SUMS") == checksum_list(checksums),
        "package checksum mismatch",
    )
    # Reject extra material so a package cannot silently include another note.
    require(
        set(os.listdir(root))
        == files.keys() | {"SHA256SUMS"} | ({"assets"} if bound else set()),
        "unexpected file in package",
    )
    if bound:
        buckets = defaultdict(set)
        for sha in bound:
            buckets[sha[:2]].add(sha)
        with directory("assets", root) as store:
            require(
                set(os.listdir(store)) == buckets.keys(), "unexpected asset directory"
            )
            for part, names in buckets.items():
                with directory(part, store) as fd:
                    require(set(os.listdir(fd)) == names, "unexpected packaged asset")
    return {"notes": 1, "assets": len(bound), "warning": WARNING}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in (
        "verify",
        "list",
        "read",
        "inspect",
        "extract",
        "pack",
        "verify-pack",
        "compare",
    ):
        command = commands.add_parser(name)
        command.add_argument("path", type=Path)
        if name in ("read", "pack"):
            command.add_argument("id")
        if name == "compare":
            command.add_argument("report", type=Path)
        if name == "pack":
            command.add_argument("destination", type=Path)
    args = parser.parse_args()
    path = args.path
    if args.command in ("inspect", "extract"):
        with directory(path.parent) as parent:
            note = validate_note(load(parent, path.name))
        if args.command == "extract":
            return note["source"].encode()
        print(
            "独立原稿，无法推断当前版本、位置或删除状态。未随附资源为",
            json.dumps(note["bound"]),
            file=sys.stderr,
        )
        result = note
    else:
        with pinned(path, args.command == "verify-pack") as root:
            if args.command == "read":
                return selected(root, args.id)[1]["source"].encode()
            if args.command == "pack":
                target = args.destination
                require(
                    path.resolve() not in target.resolve().parents,
                    "destination inside library",
                )
                result = pack(root, args.id, target)
            elif args.command == "compare":
                result = verify(root, args.report)
            elif args.command == "verify-pack":
                result = verify_pack(root)
            else:
                result = verify(root)
                if args.command == "verify":
                    result = {
                        "notes": len(result["notes"]),
                        "versions": len(result["history"]),
                        "assets": len(result["media"]["assets"]),
                    }
    return canonical(result) + b"\n"


if __name__ == "__main__":
    try:
        sys.stdout.buffer.write(main())
    except (
        ValueError,
        TypeError,
        AttributeError,
        KeyError,
        IndexError,
        RecursionError,
        RuntimeError,
        OSError,
    ) as exc:
        print("校验失败", exc, file=sys.stderr)
        sys.exit(1)
