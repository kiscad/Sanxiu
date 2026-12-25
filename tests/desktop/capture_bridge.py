#!/usr/bin/env python3
"""Fault-inject the browser queue with disposable vaults and real CLI processes.

Run after cargo build -p writer. Does not need a browser, X11, or an account.
Every test gets a fresh configuration directory. One binary copy is shared
by the subprocesses so that rebuilding the workspace cannot change a run.
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

CANDIDATE = Path(__file__).resolve().parents[2] / "target/debug/writer"


def identifier(n):
    return f"{n:032x}"


def encode(data):
    return json.dumps(data, ensure_ascii=False, separators=(",", ":")).encode()


def request(target, n, text="隔离资料"):
    rid = identifier(n)
    return {
        "v": 1,
        "target": target,
        "request_id": rid,
        "action": "save",
        "input": {
            "request_id": rid,
            "platform": "web",
            "url": f"https://learn.example.org/{n}",
            "scope": "full",
            "title": f"Article {n}",
            "blocks": [{"kind": "paragraph", "text": text}],
        },
    }


def followup(target, n, original, action, **extra):
    return {
        "v": 1,
        "target": target,
        "request_id": identifier(n),
        "action": action,
        "event_id": identifier(original),
        **extra,
    }


def publish(path, data):
    """Match the host's private atomic rename. Never follow a receiver-side link."""
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        tmp.write(data)
    os.replace(tmp.name, path)


class Queue(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        snapshot = tempfile.TemporaryDirectory(prefix="capture-bridge-runner-")
        cls.addClassCleanup(snapshot.cleanup)
        cls.binary = Path(snapshot.name) / "writer"
        shutil.copy2(CANDIDATE, cls.binary)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="capture-bridge-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.a, self.b = self.root / "vault-a", self.root / "vault-b"
        self.spool = self.root / "config/sanxiu-dev/capture-v1"
        self.pending = self.spool / "pending"
        self.receipts = self.spool / "receipts"
        self.seed(self.a)
        self.target = self.bind(self.a)

    def invoke(self, vault, *args, stdin=None, reject=False):
        env = {
            **os.environ,
            "HOME": str(self.root),
            "XDG_CONFIG_HOME": str(self.root / "config"),
            "XDG_DATA_HOME": str(self.root / "data"),
            "XDG_CACHE_HOME": str(self.root / "cache"),
            "XDG_STATE_HOME": str(self.root / "state"),
            "SANXIU_PROFILE": "dev",
            "WRITER_DATA_DIR": str(vault),
        }
        result = subprocess.run(
            [self.binary, *args],
            input=stdin,
            env=env,
            cwd=self.root,
            check=False,
            text=True,
            capture_output=True,
            timeout=25,
        )
        if reject:
            self.assertNotEqual(
                result.returncode, 0, f"{args} unexpectedly succeeded: {result.stdout}"
            )
            self.assertGreater(result.returncode, 0, "unexpected process termination")
            return None
        self.assertEqual(result.returncode, 0, f"{args}: {result.stderr}")
        return result.stdout.strip()

    def capture(self, vault, *args):
        return json.loads(self.invoke(vault, "capture", *args))

    def seed(self, vault):
        self.invoke(vault, "new-sheet", stdin="原有笔记不应受影响")

    def bind(self, vault):
        self.assertTrue(self.capture(vault, "bind")["bound"])
        binding = json.loads((self.spool / "binding.json").read_bytes())
        self.assertRegex(binding["target"], r"^[0-9a-f]{32}$")
        return binding["target"]

    def path(self, n):
        return self.pending / (identifier(n) + ".json")

    def enqueue(self, data):
        publish(self.pending / (data["request_id"] + ".json"), encode(data))

    def ack(self, n):
        path = self.receipts / self.path(n).name
        self.assertEqual(path.stat().st_mode & 0o077, 0)
        result = json.loads(path.read_bytes())
        self.assertEqual(result["request_id"], identifier(n))
        return result

    def read(self, vault):
        return self.capture(vault, "list")

    def only(self, vault, n):
        rows = self.read(vault)
        self.assertEqual([r["request_id"] for r in rows], [identifier(n)])
        return self.capture(vault, "show", rows[0]["source_id"])

    def test_different_vault_cannot_receive(self):
        self.seed(self.b)
        self.enqueue(request(self.target, 1))
        self.invoke(self.b, "capture", "drain", reject=True)
        self.assertEqual(self.read(self.b), [])
        self.assertTrue(self.path(1).exists())
        other = self.bind(self.b)
        self.assertNotEqual(other, self.target)
        self.enqueue(request(other, 2))
        self.assertEqual(self.capture(self.b, "drain")["committed"], 1)
        self.only(self.b, 2)
        self.assertTrue(self.path(1).exists())
        self.assertEqual(self.read(self.a), [])

    def test_reselect_original_vault_resumes_its_sealed_request(self):
        self.seed(self.b)
        self.enqueue(request(self.target, 1))
        self.bind(self.b)
        self.assertEqual(self.capture(self.b, "drain")["committed"], 0)
        self.assertEqual(self.read(self.b), [])
        self.assertEqual(self.bind(self.a), self.target)
        report = self.capture(self.a, "drain")
        self.assertEqual(report["committed"], 1, report)
        self.only(self.a, 1)
        self.assertEqual(self.ack(1)["status"], "committed")
        self.assertFalse(self.path(1).exists())
        self.assertEqual(self.capture(self.a, "drain")["committed"], 0)

    def test_recreated_same_path_never_inherits_binding(self):
        self.enqueue(request(self.target, 1))
        self.a.rename(self.root / "original")
        self.seed(self.a)
        self.invoke(self.a, "capture", "drain", reject=True)
        self.assertNotEqual(self.bind(self.a), self.target)
        self.assertEqual(self.capture(self.a, "drain")["committed"], 0)
        self.assertEqual(self.read(self.a), [])
        self.assertTrue(self.path(1).exists())

    def test_same_directory_replaced_database_cannot_consume(self):
        self.enqueue(request(self.target, 1))
        self.seed(self.b)
        # The directory and its path are unchanged, only the vault identity changes.
        for f in self.a.glob("library.sqlite*"):
            f.rename(self.root / ("old-" + f.name))
        for f in self.b.glob("library.sqlite*"):
            f.rename(self.a / f.name)
        self.invoke(self.a, "capture", "drain", reject=True)
        self.assertTrue(self.path(1).exists())
        self.assertEqual(self.read(self.a), [])

    def test_explicit_unbind_revokes_target(self):
        self.assertFalse(self.capture(self.a, "unbind")["bound"])
        self.enqueue(request(self.target, 1))
        self.invoke(self.a, "capture", "drain", reject=True)
        self.assertNotEqual(self.bind(self.a), self.target)
        self.assertEqual(self.capture(self.a, "drain")["committed"], 0)
        self.assertEqual(self.read(self.a), [])

    def test_same_payload_retry_lost_receipt_and_conflict(self):
        data = request(self.target, 1)
        self.enqueue(data)
        self.assertEqual(self.capture(self.a, "drain")["committed"], 1)
        receipt = self.ack(1)
        self.assertEqual(receipt["status"], "committed")
        self.assertEqual(receipt["digest"], hashlib.sha256(encode(data)).hexdigest())
        self.enqueue(data)
        self.assertEqual(self.capture(self.a, "drain")["committed"], 0)
        self.assertEqual(self.ack(1), receipt)
        self.assertFalse(self.path(1).exists())
        # Crash window between a SQLite commit and publication of its acknowledgement.
        (self.receipts / self.path(1).name).unlink()
        self.enqueue(data)
        self.capture(self.a, "drain")
        self.assertEqual(self.ack(1), receipt)
        self.enqueue(request(self.target, 1, "不得覆盖原文"))
        self.capture(self.a, "drain")
        self.assertEqual(self.ack(1), receipt)
        article = self.only(self.a, 1)
        self.assertEqual(article["blocks"][0]["text"], "隔离资料")
        self.assertEqual(article["summary"]["versions"], 1)

    def test_followups_queued_before_save_and_cancelled_replay(self):
        self.enqueue(followup(self.target, 2, 1, "note", note="我的疑问"))
        self.enqueue(request(self.target, 1))
        self.assertEqual(self.capture(self.a, "drain")["committed"], 2)
        self.assertEqual(self.only(self.a, 1)["notes"], ["我的疑问"])
        self.enqueue(followup(self.target, 3, 1, "undo"))
        self.capture(self.a, "drain")
        self.assertEqual(self.ack(1)["status"], "cancelled")
        self.enqueue(request(self.target, 1))
        self.enqueue(followup(self.target, 4, 1, "note", note="迟到的附言"))
        self.capture(self.a, "drain")
        self.assertEqual(self.ack(4)["status"], "failed")
        self.assertEqual(self.ack(1)["status"], "cancelled")

    def test_replayed_note_after_lost_receipt(self):
        note = followup(self.target, 2, 1, "note", note="第一行\n第二行")
        self.enqueue(request(self.target, 1))
        self.enqueue(note)
        self.capture(self.a, "drain")
        self.assertEqual(self.ack(2)["status"], "committed")
        before = self.only(self.a, 1)["notes"]
        (self.receipts / self.path(2).name).unlink()
        self.enqueue(note)
        self.capture(self.a, "drain")
        self.assertEqual(self.only(self.a, 1)["notes"], before)

    def test_invalid_json_and_old_protocol_do_not_block(self):
        publish(self.path(1), b"{")
        self.enqueue({**request(self.target, 2), "v": 0})
        self.enqueue(request(self.target, 3))
        report = self.capture(self.a, "drain")
        self.assertEqual(report["committed"], 1)
        self.only(self.a, 3)
        self.assertEqual(self.ack(2)["status"], "failed")

    def test_unsafe_and_damaged_entries_do_not_block_other_requests(self):
        for n, problem in enumerate(
            ("public", "symlink", "directory", "bad-receipt", "oversize"), 1
        ):
            with self.subTest(problem=problem):
                path = self.path(n)
                good = 100 + n
                other = self.root / "unrelated"
                unaffected = encode(request(self.target, n, "不得读取软链内容"))
                publish(other, unaffected)
                if problem == "symlink":
                    path.symlink_to(other)
                elif problem == "directory":
                    path.mkdir(mode=0o700)
                elif problem == "bad-receipt":
                    self.enqueue(request(self.target, n))
                    publish(self.receipts / path.name, b"{")
                else:
                    self.enqueue(request(self.target, n))
                    if problem == "public":
                        path.chmod(0o644)
                    else:
                        with path.open("r+b") as fp:
                            fp.truncate((92 << 20) + 1)
                self.enqueue(request(self.target, good))
                try:
                    self.capture(self.a, "drain")
                    self.assertEqual(self.ack(good)["status"], "committed")
                    self.assertNotIn(
                        identifier(n), [r["request_id"] for r in self.read(self.a)]
                    )
                    self.assertEqual(other.read_bytes(), unaffected)
                finally:
                    if path.is_dir():
                        path.rmdir()
                    else:
                        path.unlink(missing_ok=True)
                    (self.receipts / path.name).unlink(missing_ok=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=CANDIDATE)
    args = parser.parse_args()
    CANDIDATE = args.binary.resolve(strict=True)
    unittest.main(argv=[__file__], verbosity=2)
