"""Native framing, staging, isolation and replay. No installed browser or user data required."""

import base64
import hashlib
import json
import os
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from host import bridge, install

TARGET = "a" * 32
REQUEST = "b" * 32


def save():
    return {
        "v": 1,
        "target": TARGET,
        "request_id": REQUEST,
        "action": "save",
        "input": {
            "request_id": REQUEST,
            "url": "https://learning.example.org/a",
            "platform": "web",
            "scope": "full",
            "blocks": [
                {"kind": "paragraph", "text": "正文 👋"},
                {"kind": "image", "text": "图一"},
            ],
        },
    }


def frame(body):
    raw = bridge.encoded(body)
    return struct.pack("=I", len(raw)) + raw


class HostTest(unittest.TestCase):
    def setUp(self):
        logging = patch("builtins.print")
        logging.start()
        self.addCleanup(logging.stop)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.pending = self.root / "pending" / (REQUEST + ".json")
        self.binding()
        self.session = bridge.Session(self.root)

    def binding(self, target=TARGET):
        install.atomic(
            self.root / "binding.json",
            bridge.encoded({"target": target, "label": "临时文库", "vault": "private"}),
            0o600,
        )

    def rpc(self, op, **kw):
        return self.session.call(dict(v=1, op=op, **kw))

    def begin(self, buf, slot=None):
        self.rpc(
            "begin", size=len(buf), digest=hashlib.sha256(buf).hexdigest(), slot=slot
        )

    def part(self, buf, offset=0):
        return self.rpc("part", data=base64.b64encode(buf).decode(), offset=offset)

    def send(self, obj):
        buf = bridge.encoded(obj)
        self.begin(buf)
        self.part(buf)
        return self.rpc("seal")

    def test_hello_never_returns_vault(self):
        self.assertEqual(self.rpc("hello"), {"target": TARGET, "label": "临时文库"})
        self.assertRaisesRegex(
            bridge.Invalid, "upgrade", self.session.call, {"v": 0, "op": "hello"}
        )
        self.assertRaisesRegex(bridge.Invalid, "operation", self.rpc, "fetch")
        self.assertRaisesRegex(
            bridge.Invalid, "changed", self.rpc, "status", target="c" * 32, id=REQUEST
        )
        (self.root / "binding.json").unlink()
        self.assertRaisesRegex(bridge.Invalid, "unbound", self.rpc, "hello")

    def test_reordered_duplicate_and_interrupted_chunks(self):
        data = bridge.encoded(save())
        self.begin(data)
        self.assertRaises(bridge.Invalid, self.part, data[4:], 4)
        self.part(data[:4])
        self.assertEqual(self.part(data[:4]), {"offset": 4})
        self.assertRaisesRegex(bridge.Invalid, "conflict", self.part, b"x")
        self.assertRaisesRegex(bridge.Invalid, "incomplete", self.rpc, "seal")
        self.session.close()
        self.assertFalse(self.pending.exists())

    def test_replay_before_and_after_commit(self):
        self.assertEqual(self.send(save())["status"], "staged")
        self.assertFalse(self.pending.exists())
        self.assertEqual(self.rpc("finish")["status"], "pending")
        self.assertEqual(self.pending.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.send(save())["status"], "pending")
        receipt = {
            "request_id": REQUEST,
            "target": TARGET,
            "status": "committed",
            "scope": "full",
            "missing": 1,
            "digest": hashlib.sha256(self.pending.read_bytes()).hexdigest(),
        }
        install.atomic(
            self.root / "receipts" / self.pending.name, bridge.encoded(receipt), 0o600
        )
        self.pending.unlink()
        self.assertEqual(self.send(save())["status"], "committed")
        altered = save()
        altered["input"]["title"] = "更改"
        self.assertRaisesRegex(bridge.Invalid, "conflict", self.send, altered)

    def test_sealed_body_survives_interrupted_image(self):
        self.send(save())
        self.begin(b"12345678", slot=1)
        self.part(b"1234")
        self.session.close()
        self.assertEqual(json.loads(self.pending.read_bytes()), save())

    def test_separate_is_only_valid_for_a_saved_article(self):
        data = save() | {"separate": True}
        data["input"]["scope"] = "partial"
        for value in (1, "true", None):
            self.assertRaises(bridge.Invalid, self.send, data | {"separate": value})
        link = {k: v for k, v in data["input"].items() if k != "blocks"} | {
            "scope": "link"
        }
        self.assertRaises(bridge.Invalid, self.send, data | {"input": link})
        undo = {k: v for k, v in data.items() if k != "input"}
        self.assertRaises(
            bridge.Invalid, self.send, undo | {"action": "undo", "event_id": "d" * 32}
        )
        self.assertEqual(self.send(data)["status"], "staged")
        self.assertEqual(self.rpc("finish")["status"], "pending")
        self.assertEqual(json.loads(self.pending.read_bytes()), data)
        self.assertEqual(self.send(data)["status"], "pending")
        self.assertRaisesRegex(
            bridge.Invalid, "conflict", self.send, data | {"separate": False}
        )

    def test_dead_host_recovers_only_its_original_target(self):
        self.send(save())
        bridge.recover(self.root)
        self.assertFalse(self.pending.exists())
        os.close(self.session.fd)  # process terminated
        self.binding("c" * 32)
        bridge.recover(self.root)
        self.assertFalse(self.pending.exists())
        self.binding()
        bridge.recover(self.root)
        self.assertEqual(json.loads(self.pending.read_bytes()), save())
        bridge.recover(self.root)
        self.assertEqual(len(list(self.pending.parent.iterdir())), 1)

    def test_wrong_target_never_published(self):
        self.send(save())
        self.binding("c" * 32)
        self.assertRaisesRegex(bridge.Invalid, "changed", self.session.close)
        self.assertFalse(self.pending.exists())

    def test_reject_unsafe_input_before_disk(self):
        for change in [
            {"url": "https://someone:secret@site.org/"},
            {"url": "https://site.org/?access_token=private"},
            {"url": "https://site.org/?%74oken=a"},
            {"url": "https://m.weibo.cn/status/1"},
            {"url": "https://x.com./a/status/1"},
            {"url": "https://writer.substack.com/p/test"},
            {"cookie": "a"},
            {"request_id": "../test"},
            {"blocks": [{"kind": "image", "image": "abc"}]},
            {"blocks": [{"kind": "paragraph", "text": "Bearer PRIVATE_0000000"}]},
            {"blocks": [{"kind": "paragraph", "url": "writer-local://notes/12"}]},
        ]:
            item = save()
            item["input"].update(change)
            self.assertRaises(bridge.Invalid, self.send, item)
            self.assertFalse(any((self.root / "staging").iterdir()))
            self.assertFalse(any(self.pending.parent.iterdir()))

    def test_limits_and_private_directories(self):
        self.assertRaisesRegex(
            bridge.Invalid,
            "size",
            self.rpc,
            "begin",
            size=bridge.MAX_BODY + 1,
            digest="c" * 64,
        )
        with patch.object(bridge, "MAX_QUEUE", 1):
            self.assertRaisesRegex(bridge.Invalid, "space", self.send, save())
        self.pending.parent.chmod(0o755)
        self.assertRaisesRegex(bridge.Invalid, "permissions", bridge.Session, self.root)
        self.pending.parent.rmdir()
        self.pending.parent.symlink_to(self.root)
        self.assertRaisesRegex(bridge.Invalid, "permissions", bridge.Session, self.root)
        self.pending.parent.unlink()
        self.pending.parent.mkdir(mode=0o700)
        unrelated = self.pending.parent / ("e" * 32 + ".json")
        unrelated.symlink_to(self.root / "binding.json")
        (self.pending.parent / ".part-wrong").mkdir(mode=0o700)
        self.rpc("hello")
        self.assertEqual(self.send(save())["status"], "staged")
        self.assertEqual(self.rpc("finish")["status"], "pending")
        self.assertTrue(unrelated.is_symlink())

    def test_register_upgrade_relocate_uninstall(self):
        home = self.root / "folder with spaces"
        with patch.dict(
            os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / "config")
        ):
            for browser in ("chromium", "chrome", "testing"):
                origins = []
                for profile in ("dev", "daily"):
                    install.register(profile, browser)
                    install.register(profile, browser)
                    root, reg = install.locations(profile, browser)
                    self.assertNotEqual(root, self.root)
                    manifest = reg / ("org.sanxiu.capture." + profile + ".json")
                    info = json.loads(manifest.read_bytes())
                    [origin] = info["allowed_origins"]
                    origins.append(origin)
                    launch = info["path"]
                    result = subprocess.run(
                        [launch, "chrome-extension://wrong/"],
                        capture_output=True,
                        check=False,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(result.stdout, b"")
                    out = subprocess.check_output(
                        [launch, origin], input=frame({"v": 1, "op": "hello"})
                    )
                    self.assertEqual(struct.unpack("=I", out[:4]), (len(out) - 4,))
                    self.assertEqual(json.loads(out[4:])["error"], "unbound")
                    install.register(profile, browser, uninstall=True)
                    self.assertFalse(manifest.exists())
                    self.assertFalse(Path(launch).exists())
                    self.assertTrue((root / "pending").exists())
                self.assertNotEqual(*origins)

    def test_interrupted_native_process_and_status_reconnect(self):
        """Kill the actual host after one image fragment. The next status call recovers text."""
        home = self.root / "interrupted"
        with patch.dict(
            os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / "config")
        ):
            install.register("dev", "testing")
            root, reg = install.locations("dev", "testing")
            manifest = json.loads((reg / "org.sanxiu.capture.dev.json").read_bytes())
            command = [manifest["path"], manifest["allowed_origins"][0]]
            install.atomic(
                root / "binding.json", (self.root / "binding.json").read_bytes(), 0o600
            )

            def transfer(payload, slot=None):
                return [
                    {
                        "v": 1,
                        "op": "begin",
                        "digest": hashlib.sha256(payload).hexdigest(),
                        "size": len(payload),
                        "slot": slot,
                    },
                    {
                        "v": 1,
                        "op": "part",
                        "data": base64.b64encode(payload).decode(),
                        "offset": 0,
                    },
                    {"v": 1, "op": "seal"},
                ]

            body = bridge.encoded(save())
            image = transfer(b"12345678", 1)
            image[1]["data"] = base64.b64encode(b"1234").decode()
            with subprocess.Popen(
                command, stdin=subprocess.PIPE, stdout=subprocess.PIPE
            ) as proc:
                try:
                    for message in transfer(body) + image[:2]:
                        proc.stdin.write(frame(message))
                        proc.stdin.flush()
                        length = struct.unpack("=I", proc.stdout.read(4))[0]
                        reply = json.loads(proc.stdout.read(length))
                        self.assertNotIn("error", reply)
                finally:
                    proc.kill()
            pending = root / "pending" / self.pending.name
            self.assertFalse(pending.exists())
            query = frame({"v": 1, "op": "status", "target": TARGET, "id": REQUEST})
            for _ in range(2):
                result = subprocess.check_output(command, input=query)
                self.assertEqual(json.loads(result[4:])["status"], "pending")
            self.assertEqual(json.loads(pending.read_bytes()), save())
            self.assertEqual(list(pending.parent.iterdir()), [pending])
            self.assertFalse(any((root / "staging").iterdir()))

    def test_multichunk_receipt_loss_and_queue_pressure(self):
        item = save()
        item["input"]["blocks"][0]["text"] = "长文与空格。 " * 42000
        body = bridge.encoded(item)
        self.begin(body)
        for offset in range(0, len(body), 256 * 1024):
            self.part(body[offset : offset + 256 * 1024], offset)
        self.rpc("seal")
        image = b"\x89PNG\r\n\x1a\n" + b"x" * 1024
        self.begin(image, 1)
        self.part(image)
        self.rpc("seal")
        # Text has been staged. Running out of space during image delivery must
        # still publish the original body with one explicit empty slot.
        with patch.object(bridge, "MAX_QUEUE", len(body) + 100):
            self.rpc("finish")
        self.assertEqual(json.loads(self.pending.read_bytes()), item)
        self.assertEqual(
            self.rpc("status", id=REQUEST, target=TARGET)["status"], "pending"
        )

    def test_mac_profile_layout(self):
        with (
            patch.object(sys, "platform", "darwin"),
            patch.dict(os.environ, HOME=str(self.root), XDG_CONFIG_HOME=""),
        ):
            root, browser = install.locations("dev", "chrome")
            self.assertTrue(
                str(root).endswith(
                    "Library/Application Support/Sanxiu Dev/Settings/capture-v1"
                )
            )
            self.assertTrue(str(browser).endswith("Google/Chrome/NativeMessagingHosts"))
            (self.root / ".config/ulysses-rust").mkdir(parents=True)
            old, _ = install.locations("daily", "chromium")
            self.assertEqual(old, self.root / ".config/ulysses-rust/capture-v1")
