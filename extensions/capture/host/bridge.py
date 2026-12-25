"""Native Messaging host. One process per port. No network, desktop launch or vault access."""

import base64
import binascii
import fcntl
import hashlib
import ipaddress
import json
import os
import re
import shutil
import signal
import stat
import struct
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path
from urllib.parse import unquote, urlsplit

MIB = 1024 * 1024
MAX_FRAME, MAX_BODY, MAX_IMAGE = MIB // 2, 4 * MIB, 12 * MIB
MAX_IMAGES, MAX_QUEUE, RESERVE = 64 * MIB, 256 * MIB, 8 * MIB
IDENTIFIER = re.compile(r"[0-9a-f]{32}")
SENSITIVE = re.compile(
    r"(?:[?#&;]|\b)(?:[\w.-]{0,48}token|authorization|api[_-]?key|access_key|secret|password|"
    r"sessionid|signature|credential|subscriber[_-]?id|x-amz-[\w-]+|x-goog-[\w-]+)\s*[=:]|"
    r"[?#&;](?:auth|key|pass|session|sid|sig|code|jwt|ticket|e?mail|uid|access|unsubscribe)=|"
    r"/(?:unsubscribe|magic-link|account/login)(?:[/#?]|$)|https?://[^/\s]*@|"
    r"(?:authorization|cookie)\s*:|\bbearer\s+[\w.-]{10,}|[?&#][^#&\s]*=[^#&\s]*@",
    re.IGNORECASE,
)
SCOPES = {"selection", "link", "full", "partial", "preview"}
KINDS = {
    "paragraph",
    "heading",
    "quote",
    "code",
    "list",
    "table",
    "footnote",
    "formula",
    "image",
    "gap",
    "link",
}


class Invalid(Exception):
    pass


def require(condition, error="invalid"):
    if not condition:
        raise Invalid(error)


def check_id(value):
    require(isinstance(value, str) and IDENTIFIER.fullmatch(value))
    return value


def clean(value, limit):
    require(
        isinstance(value, str) and len(value.encode()) <= limit and "\x00" not in value
    )
    require(
        not SENSITIVE.search(value) and not SENSITIVE.search(unquote(value)), "private"
    )
    return value


def check_url(value):
    clean(value, 8192)
    require(not re.search(r"[\s\\\x00-\x1f\x7f]", value))
    u = urlsplit(value)
    require(
        u.scheme in ("http", "https")
        and u.hostname
        and not u.username
        and not u.password
    )
    require(u.port is None or 0 < u.port <= 65535)
    domain = unquote(u.hostname).lower().rstrip(".")
    require(domain.isascii() and re.fullmatch(r"[a-z0-9.:-]+", domain))
    require(
        not re.search(
            r"(^|\.)(localhost|localhost\.localdomain|local|internal|lan|home|arpa)$",
            domain,
        )
    )
    if re.fullmatch(r"[0-9.]+", domain) or ":" in domain:
        require(ipaddress.ip_address(domain).is_global and ":" not in domain)
    return domain


def validate(data):
    require(isinstance(data, dict) and type(data.get("v")) is int and data["v"] == 1)
    common = {"v", "target", "request_id", "action"}
    check_id(data["target"])
    request = check_id(data["request_id"])
    action = data["action"]
    if action != "save":
        require(action in ("note", "open", "undo"))
        require(
            set(data)
            == common | {"event_id"} | ({"note"} if action == "note" else set())
        )
        require(check_id(data["event_id"]) != request)
        if action == "note":
            require(clean(data["note"], 4096).strip())
        return
    separate = data.get("separate", False)
    require(type(separate) is bool)
    require(
        set(data)
        == common | {"input"} | ({"separate"} if "separate" in data else set())
    )
    item = data["input"]
    require(isinstance(item, dict) and item["request_id"] == request)
    require(
        set(item)
        <= {
            "request_id",
            "url",
            "platform",
            "scope",
            "title",
            "author",
            "published",
            "blocks",
            "gaps",
        }
    )
    domain = check_url(item["url"])
    require(
        item["platform"] in ("web", "x", "weibo", "substack")
        and item["scope"] in SCOPES
    )
    if item["scope"] == "link":
        require(not separate)
        require(set(item) == {"request_id", "url", "platform", "scope"})
        return
    require(item["platform"] == "web")
    for name in (
        "x.com",
        "twitter.com",
        "t.co",
        "weibo.com",
        "weibo.cn",
        "t.cn",
        "substack.com",
        "substack.net",
        "substackcdn.com",
    ):
        require(domain != name and not domain.endswith("." + name), "restricted")
    for key, size in (("title", 4096), ("author", 1024), ("published", 256)):
        clean(item.get(key, ""), size)
    gaps = item.get("gaps", [])
    require(isinstance(gaps, list) and len(gaps) <= 100)
    for gap in gaps:
        clean(gap, 1024)
    blocks = item["blocks"]
    require(isinstance(blocks, list) and 0 < len(blocks) <= 20000)
    images = 0
    for block in blocks:
        require(
            isinstance(block, dict) and set(block) <= {"kind", "text", "url", "level"}
        )
        require(block["kind"] in KINDS)
        clean(block.get("text", ""), MAX_BODY)
        if "url" in block:
            check_url(block["url"])
        if "level" in block:
            require(type(block["level"]) is int and 1 <= block["level"] <= 6)
        images += block["kind"] == "image"
    require(images <= 100)


def encoded(obj):
    return json.dumps(
        obj, ensure_ascii=False, separators=(",", ":"), allow_nan=False
    ).encode()


def private(path, directory=False):
    st = path.lstat()
    require(st.st_uid == os.getuid() and not st.st_mode & 0o077, "permissions")
    require(
        stat.S_ISDIR(st.st_mode)
        if directory
        else stat.S_ISREG(st.st_mode) and st.st_nlink == 1,
        "permissions",
    )
    return st


def read(path, limit=16384):
    require(private(path).st_size <= limit)
    return json.loads(path.read_bytes())


@contextmanager
def queue_lock(root):
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def sync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def space(root, needed):
    total = 0
    for directory in ("pending", "staging"):
        for p in (root / directory).iterdir():
            try:
                size = private(p).st_size
                if size <= 92 * MIB:
                    total += size
            except (FileNotFoundError, Invalid):
                # Concurrent consumption and unrelated unsafe entries do not
                # block new captures. Filesystem free space is checked separately.
                continue
    require(
        total + needed <= MAX_QUEUE and shutil.disk_usage(root).free > needed + RESERVE,
        "space",
    )


def atomic(root, path, payload, hold=False):
    space(root, len(payload))
    with tempfile.NamedTemporaryFile(
        dir=path.parent, prefix=".part-", delete=False
    ) as tmp:
        try:
            tmp.write(payload)
            tmp.flush()
            os.fsync(tmp.fileno())
            if hold:
                fcntl.flock(tmp, fcntl.LOCK_EX)
            os.replace(tmp.name, path)
            sync_dir(path.parent)
            return os.dup(tmp.fileno()) if hold else None
        finally:
            Path(tmp.name).unlink(missing_ok=True)


def binding(root):
    try:
        info = read(root / "binding.json")
    except FileNotFoundError:
        raise Invalid("unbound") from None
    return {"target": check_id(info["target"]), "label": clean(info["label"], 1024)}


def status(root, target, request, digest=None):
    name = request + ".json"
    try:
        receipt = read(root / "receipts" / name)
    except FileNotFoundError:
        try:
            pending = root / "pending" / name
            file = private(pending)
            if digest:
                require(
                    file.st_size <= 92 * MIB
                    and hashlib.sha256(pending.read_bytes()).hexdigest() == digest,
                    "conflict",
                )
            # A pending file can be large. Read only our compact envelope prefix.
            with pending.open("rb") as f:
                require(
                    ('"target":"' + target + '"').encode() in f.read(150), "changed"
                )
            return {"status": "pending"}
        except FileNotFoundError:
            # A consumer may atomically acknowledge and unlink between these reads.
            try:
                receipt = read(root / "receipts" / name)
            except FileNotFoundError:
                return {"status": "unknown"}
    require(receipt["target"] == target and receipt["request_id"] == request, "changed")
    if digest:
        require(receipt.get("digest") == digest, "conflict")
    require(receipt["status"] in ("committed", "failed", "cancelled"))
    scope, missing = receipt.get("scope", ""), receipt.get("missing", 0)
    require(
        isinstance(scope, str)
        and len(scope) <= 64
        and type(missing) is int
        and 0 <= missing <= 20000
    )
    return {"status": receipt["status"], "scope": scope, "missing": missing}


def recover(root):
    """A closed or killed writer releases its lock. Publish only sealed text for the same target."""
    with queue_lock(root):
        current = binding(root)["target"]
        for directory in ("pending", "staging"):
            for leftover in (root / directory).glob(".part-*"):
                # All publishers hold the directory lock.
                try:
                    private(leftover)
                    leftover.unlink(missing_ok=True)
                except (FileNotFoundError, Invalid):
                    continue
        for draft in (root / "staging").glob("*.json"):
            if not IDENTIFIER.fullmatch(draft.stem):
                continue
            try:
                st = private(draft)
                with draft.open("rb") as f:
                    fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    if st.st_size > MAX_BODY:
                        continue
                    data = json.load(f)
                    validate(data)
                    if data["target"] != current or data["request_id"] != draft.stem:
                        continue
                    if status(root, current, draft.stem)["status"] == "unknown":
                        os.replace(draft, root / "pending" / draft.name)
                        sync_dir(root / "pending")
                    else:
                        draft.unlink()
            except (
                OSError,
                RecursionError,
                Invalid,
                ValueError,
                KeyError,
                TypeError,
            ):
                continue


class Session:
    """Chunks remain in memory until schema and credentials have been checked."""

    def __init__(self, root):
        self.root = root
        self.data = self.transfer = self.fd = None
        self.image_bytes = 0
        private(root, True)
        for name in ("staging", "pending", "receipts"):
            path = root / name
            path.mkdir(mode=0o700, exist_ok=True)
            private(path, True)

    def call(self, msg):
        require(
            isinstance(msg, dict) and type(msg.get("v")) is int and msg["v"] == 1,
            "upgrade",
        )
        op = msg["op"]
        if op == "hello":
            recover(self.root)
            return binding(self.root)
        if op == "status":
            target = check_id(msg["target"])
            require(binding(self.root)["target"] == target, "changed")
            rid = check_id(msg["id"])
            if (self.root / "staging" / (rid + ".json")).exists():
                recover(self.root)
            return status(self.root, target, rid)
        if op == "begin":
            require(not self.transfer)
            size, digest = msg["size"], msg["digest"]
            slot = msg.get("slot")
            if self.data is None:
                require(slot is None)
            else:
                blocks = self.data["input"]["blocks"]
                require(
                    type(slot) is int
                    and 0 <= slot < len(blocks)
                    and blocks[slot]["kind"] == "image"
                    and "image" not in blocks[slot]
                )
                require(
                    type(size) is int and self.image_bytes + size <= MAX_IMAGES, "size"
                )
            require(
                type(size) is int
                and 0 < size <= (MAX_BODY if slot is None else MAX_IMAGE),
                "size",
            )
            require(re.fullmatch("[0-9a-f]{64}", digest))
            self.transfer = (slot, size, digest, bytearray())
            return {}
        if op == "part":
            require(self.transfer)
            _, size, _, buf = self.transfer
            pos = msg["offset"]
            chunk = base64.b64decode(msg["data"], validate=True)
            require(
                type(pos) is int
                and 0 <= pos <= len(buf)
                and chunk
                and pos + len(chunk) <= size
            )
            if pos == len(buf):
                buf.extend(chunk)
            else:
                require(buf[pos : pos + len(chunk)] == chunk, "conflict")
            return {"offset": len(buf)}
        if op == "seal":
            require(self.transfer)
            slot, size, digest, buf = self.transfer
            require(
                len(buf) == size and hashlib.sha256(buf).hexdigest() == digest,
                "incomplete",
            )
            self.transfer = None
            if slot is not None:
                require(
                    buf.startswith((b"\x89PNG\r\n\x1a\n", b"\xff\xd8\xff"))
                    or (buf.startswith(b"RIFF") and buf[8:12] == b"WEBP"),
                    "media",
                )
                self.data["input"]["blocks"][slot]["image"] = base64.b64encode(
                    buf
                ).decode()
                self.image_bytes += size
                return {}
            data = json.loads(buf.decode("utf-8"))
            validate(data)
            require(encoded(data) == buf, "encoding")
            target, rid = data["target"], data["request_id"]
            require(('"target":"' + target + '"').encode() in buf[:150])
            self.draft = self.root / "staging" / (rid + ".json")
            with queue_lock(self.root):
                require(binding(self.root)["target"] == target, "changed")
                receipt = status(self.root, target, rid, digest)
                if receipt["status"] != "unknown":
                    return receipt
                require(not self.draft.exists(), "busy")
                self.fd = atomic(self.root, self.draft, buf, hold=True)
                self.data = data
            return {"status": "staged"}
        if op == "finish":
            require(self.data and not self.transfer)
            return self.publish()
        raise Invalid("operation")

    def publish(self):
        target, rid = self.data["target"], self.data["request_id"]
        pending = self.root / "pending" / self.draft.name
        with queue_lock(self.root):
            require(binding(self.root)["target"] == target, "changed")
            require(status(self.root, target, rid)["status"] == "unknown", "conflict")
            if self.image_bytes:
                try:
                    atomic(self.root, pending, encoded(self.data))
                except (Invalid, OSError):
                    # Fall back to the sealed, fsynced body. Empty image slots are explicit.
                    if not pending.exists():
                        os.replace(self.draft, pending)
                self.draft.unlink(missing_ok=True)
            else:
                os.replace(self.draft, pending)
            sync_dir(pending.parent)
            sync_dir(self.draft.parent)
            os.close(self.fd)
            self.fd = self.data = None
            self.image_bytes = 0
        return {"status": "pending"}

    def close(self):
        if self.data:
            try:
                self.publish()
            finally:
                if self.fd is not None:
                    os.close(self.fd)


def respond(payload):
    raw = encoded({"v": 1, **payload})
    require(len(raw) <= 16384)
    sys.stdout.buffer.write(struct.pack("=I", len(raw)) + raw)
    sys.stdout.buffer.flush()


def serve(root):
    session = Session(root)
    try:
        while True:
            signal.alarm(60)
            head = sys.stdin.buffer.read(4)
            if len(head) != 4:
                break
            size = struct.unpack("=I", head)[0]
            require(0 < size <= MAX_FRAME, "size")
            body = sys.stdin.buffer.read(size)
            require(len(body) == size)
            result = session.call(json.loads(body.decode("utf-8")))
            respond(result)
    finally:
        signal.alarm(0)
        session.close()


if __name__ == "__main__":
    os.umask(0o077)
    if (
        len(sys.argv) != 3
        or not re.fullmatch("chrome-extension://[a-p]{32}/", sys.argv[1])
        or sys.argv[1] != sys.argv[2]
    ):
        sys.exit(1)
    try:
        serve(Path(__file__).resolve().parents[1])
    except (
        Invalid,
        OSError,
        ValueError,
        KeyError,
        TypeError,
        RecursionError,
        binascii.Error,
    ) as exc:
        try:
            respond({"error": str(exc) if isinstance(exc, Invalid) else "invalid"})
        except OSError:
            pass
