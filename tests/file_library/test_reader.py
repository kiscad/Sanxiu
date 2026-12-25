"""Cross-check the standalone reader with a hand-built directory, no Rust bindings."""

import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

READER = Path(__file__).resolve().parents[2] / "tools" / "read_file_library.py"
SOURCE = "山e\u0301\r\n(tbl)\n〔注〕"
URI = "writer-local://sheet/other?created=3"


def encode(obj):
    return json.dumps(
        obj, ensure_ascii=False, separators=(",", ":"), sort_keys=True
    ).encode()


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def signed(note):
    return {**note, "content_sha256": sha(encode(note))}


class ReaderTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.vault = self.dir / "B"
        self.vault.mkdir()
        (self.vault / "library.sqlite").mkdir()
        self.pack = self.dir / "p"
        self.id = "手稿"
        self.asset = sha(b"photo")
        self.literal = sha(b"literal")
        self.prior = sha(b"past")
        self.note = {
            "format": 1,
            "kind": "sanxiu-note",
            "required": [],
            "id": self.id,
            "created_at": 1,
            "revision": 2,
            "markup": "xl-v1",
            "source": SOURCE,
            "links": [URI],
            "bound": [self.asset],
            "unbound": [self.literal],
            "objects": [
                {
                    "id": "A",
                    "start": 8,
                    "end": 13,
                    "kind": {
                        "Table": {
                            "caption": "表",
                            "rows": [
                                [
                                    {"text": "真值", "is_placeholder": False},
                                    {"text": "示例", "is_placeholder": True},
                                ]
                            ],
                        }
                    },
                },
                {
                    "id": "B",
                    "start": 14,
                    "end": 23,
                    "kind": {
                        "Annotation": {
                            "note": {
                                "source": "私密注解",
                                "objects": [
                                    {
                                        "id": "C",
                                        "start": 0,
                                        "end": 3,
                                        "kind": {
                                            "Image": {
                                                "caption": "",
                                                "asset": self.asset,
                                            }
                                        },
                                    }
                                ],
                            }
                        }
                    },
                },
            ],
        }
        self.single = self.dir / "sample.note.json"
        self.single.write_bytes(encode(signed(self.note)))

    def invoke(self, *args, ok=True):
        p = subprocess.run(
            [sys.executable, "-I", "-S", READER, *args],
            capture_output=True,
            check=False,
        )
        if ok:
            self.assertEqual(p.returncode, 0, p.stderr)
        else:
            self.assertNotEqual(p.returncode, 0)
            self.assertFalse(p.stdout)
            self.assertNotIn(b"Traceback", p.stderr)
        return p.stdout

    def put(self, path, raw):
        name = path.replace("HASH", sha(raw))
        dest = self.vault / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(raw)
        return {"path": name, "sha256": sha(raw), "byte_len": len(raw)}

    def build(self, corrupt_logic=False, null_reference=False):
        library = "b49ea9a3-6020-438e-8fd3-e07355db8ac4"
        instance = "a8ebe298-45bf-40c6-8400-9a6f0d119138"
        base = {"format": 1, "library_id": library, "sequence": 1}
        part = "manifests/HASH.json"
        bucket = sha(self.id.encode())[:2]
        self.put(
            "FORMAT",
            encode(
                {
                    "format": 1,
                    "kind": "sanxiu-library",
                    "library_id": library,
                    "min_reader": 1,
                    "min_writer": 1,
                    "required": [],
                }
            ),
        )
        doc = signed(self.note)
        row = {
            "id": self.id,
            "head_rev": 2,
            "created_at": 1,
            "markup": "xl-v1",
            "order_key": 1,
            "deleted": 0,
            "group_id": "inbox",
            "file": self.put(f"notes/{bucket}/HASH.note.json", encode(doc)),
        }
        files = [
            self.put(f"assets/{sha(data)[:2]}/HASH", data)
            for data in (b"photo", b"literal", b"past")
        ]
        resources = {
            "instance_id": instance,
            "asset_count": 3,
            "capture_present": False,
            "capture_image_count": 0,
            "files": files,
        }
        state = {"instance_id": instance, "workspace_state": [], "resources": resources}
        old = signed(
            {
                **self.note,
                "revision": 1,
                "source": "asset://" + self.prior,
                "bound": [self.prior],
                "unbound": [],
                "objects": [],
                "links": [],
            }
        )
        reused = self.put(f"history/{bucket}/HASH.note.json", encode(old))
        history = [
            {
                "id": v,
                "sheet_id": self.id,
                "rev": 1,
                "label": v,
                "created_at": k + 1,
                "order_key": k,
                "file": reused,
            }
            for v, k in (("版一", 2), ("版二", 1))
        ]
        logical_history = [{**v, "file": old["content_sha256"]} for v in history]
        parts = {
            "directory": {
                "spaces": [{"id": "notes"}, {"id": "projects"}],
                "nodes": [
                    {
                        "id": "inbox",
                        "space_id": "notes",
                        "parent_id": None,
                        "order_key": 1,
                    }
                ],
                "trash": [],
            },
            "history": history,
            "relations": {
                "keywords": [
                    {"id": "tag", "name": "标签"},
                    {"id": "foreign", "name": "不可携带"},
                ],
                "sheet_keywords": [{"sheet_id": self.id, "keyword_id": "tag"}],
                "sheet_goals": [],
                "sheet_pins": [],
                "glue_members": [],
                "filters": [],
            },
            "media": {
                "assets": [
                    {"sha256": f["sha256"], "byte_len": f["byte_len"]} for f in files
                ],
                "asset_refs": [
                    {
                        "owner_id": self.id,
                        "owner_kind": "sheet",
                        "sha256": f["sha256"],
                        "role": "history" if f["sha256"] == self.prior else "file",
                    }
                    for f in files
                ],
            },
        }
        logical = sha(
            encode(
                {
                    **parts,
                    "history": logical_history,
                    "notes": [{**row, "file": doc["content_sha256"]}],
                }
            )
        )
        tables = {
            k: {name: sha(encode(table)) for name, table in parts[k].items()}
            for k in ("directory", "relations", "media")
        }
        self.report = {
            "logical_sha256": logical,
            "inventory": {
                **tables,
                "history": {
                    sha(v["id"].encode()): sha(encode(v)) for v in logical_history
                },
                "notes": {
                    sha(self.id.encode()): sha(
                        encode({**row, "file": doc["content_sha256"]})
                    )
                },
            },
        }
        parts[f"notes-{bucket}"] = [row]
        head = dict(
            **base,
            parts={k: self.put(part, encode(v)) for k, v in parts.items()},
            logical_sha256="0" * 64 if corrupt_logic else logical,
            local=self.put("local/state.json", encode(state)),
            report=self.put("local/migration.json", encode(self.report)),
        )
        if null_reference:
            head["report"] = None
        self.put("CURRENT", encode(dict(**base, root=self.put(part, encode(head)))))

    def test_offline_and_portable(self):
        self.build()
        self.assertEqual(
            json.loads(self.invoke("verify", self.vault)),
            {"notes": 1, "versions": 2, "assets": 3},
        )
        listing = json.loads(self.invoke("list", self.vault))
        self.assertEqual(listing["notes"][0]["id"], self.id)
        old, copy = listing["history"]
        self.assertEqual(old["file"], copy["file"])
        self.assertNotEqual(old["id"], copy["id"])
        self.assertEqual(self.invoke("read", self.vault, self.id), SOURCE.encode())
        self.invoke(
            "pack", self.vault, self.id, self.vault / "assets" / "bad", ok=False
        )
        self.invoke("pack", self.vault, self.id, self.pack)
        self.invoke("pack", self.vault, self.id, self.pack, ok=False)
        self.assertEqual(
            (self.pack / "note.json").read_bytes(), self.single.read_bytes()
        )
        self.vault.rename(self.dir / "removed")
        self.assertEqual(json.loads(self.invoke("verify-pack", self.pack))["assets"], 1)
        md = json.loads((self.pack / "PACK.json").read_bytes())
        self.assertEqual(md["links"], [URI])
        self.assertEqual([r["id"] for r in md["tags"]], ["tag"])
        self.assertEqual([r["sha256"] for r in md["assets"]], [self.asset])
        self.assertEqual(
            self.invoke("extract", self.pack / "note.json"), SOURCE.encode()
        )
        (self.pack / "more.note.json").write_bytes(b"private")
        self.invoke("verify-pack", self.pack, ok=False)
        (self.pack / "more.note.json").unlink()
        (self.pack / "assets" / self.asset[:2] / self.asset).write_bytes(b"xxxxx")
        self.invoke("verify-pack", self.pack, ok=False)

    def test_loose_note_and_damaged_data(self):
        self.assertEqual(
            json.loads(self.invoke("inspect", self.single)), signed(self.note)
        )
        self.assertEqual(self.invoke("extract", self.single), SOURCE.encode())
        for obj in (
            signed({**self.note, "required": ["next"]}),
            {**signed(self.note), "revision": 4},
            signed(
                {
                    **self.note,
                    "objects": [
                        {"id": "X", "start": 0, "end": 1, "kind": {"Future": {}}}
                    ],
                }
            ),
        ):
            self.single.write_bytes(encode(obj))
            self.invoke("inspect", self.single, ok=False)
        self.note["objects"][1]["kind"]["Annotation"]["note"]["objects"][0]["end"] = 1
        self.single.write_bytes(encode(signed(self.note)))
        self.invoke("extract", self.single, ok=False)
        self.single.write_bytes(b'{"format":0,' + encode(signed(self.note))[1:])
        self.invoke("extract", self.single, ok=False)

    def test_bad_digests_preserve_standalone_rescue(self):
        self.build(null_reference=True)
        self.invoke("verify", self.vault, ok=False)
        self.build(corrupt_logic=True)
        self.invoke("verify", self.vault, ok=False)
        self.assertEqual(self.invoke("extract", self.single), SOURCE.encode())
        self.build()
        path = self.vault / "assets" / self.asset[:2] / self.asset
        path.write_bytes(b"PHOTO")
        self.invoke("verify", self.vault, ok=False)
        self.invoke("pack", self.vault, self.id, self.pack, ok=False)
        self.invoke("verify-pack", self.pack, ok=False)
        self.assertEqual(self.invoke("read", self.vault, self.id), SOURCE.encode())
        (self.vault / "CURRENT").unlink()
        self.invoke("read", self.vault, self.id, ok=False)

    def test_supported_objects_and_depth(self):
        note = self.note
        for i, kind in enumerate(
            (
                {"Equation": {"latex": "x", "is_block": True}},
                {"Video": {"url": "https://example.invalid", "caption": "视频"}},
                {
                    "Link": {
                        "url": URI,
                        "target_heading": None,
                        "fallback_label": "链接",
                    }
                },
            )
        ):
            note["objects"].append({"id": str(i), "start": 0, "end": 0, "kind": kind})
        nested = {"source": "", "objects": []}
        for depth in range(1, 18):
            obj = {
                "id": "f",
                "start": 0,
                "end": 0,
                "kind": {"Footnote": {"body": nested}},
            }
            nested = {"source": "", "objects": [obj]}
            if depth in (16, 17):
                value = signed({**note, "objects": [*note["objects"], obj]})
                self.single.write_bytes(encode(value))
                output = self.invoke("inspect", self.single, ok=depth == 16)
                if depth == 16:
                    self.assertEqual(json.loads(output), value)
        note["objects"].append(note["objects"][0])
        self.single.write_bytes(encode(signed(note)))
        self.invoke("inspect", self.single, ok=False)

    def test_compare_external_inventory(self):
        self.build()
        source = self.dir / "external.json"
        source.write_bytes(encode(self.report))
        self.assertEqual(
            json.loads(self.invoke("compare", self.vault, source))["differences"], 0
        )
        token = sha(self.id.encode())
        self.report["inventory"]["notes"][token] = "a" * 64
        del self.report["inventory"]["media"]["asset_refs"]
        self.report["inventory"]["media"]["private-data"] = "b" * 64
        source.write_bytes(encode(self.report))
        p = subprocess.run(
            [sys.executable, "-I", "-S", READER, "compare", self.vault, source],
            capture_output=True,
            check=False,
        )
        self.assertNotEqual(p.returncode, 0)
        self.assertNotIn(b"private-data", p.stderr)
        self.assertNotIn(self.id.encode(), p.stderr)
        self.assertIn(token.encode(), p.stderr)
        self.assertEqual(json.loads(p.stderr)["differences"], 3)

    def test_reader_only_compatibility_and_mixed_formats(self):
        self.build()
        fmt = self.vault / "FORMAT"
        data = json.loads(fmt.read_bytes())
        data["min_writer"] = 2
        fmt.write_bytes(encode(data))
        self.invoke("verify", self.vault)
        for field, value in (
            ("min_reader", 2),
            ("required", ["unknown"]),
            ("min_writer", -1),
        ):
            fmt.write_bytes(encode({**data, field: value}))
            self.invoke("verify", self.vault, ok=False)
        fmt.write_bytes(encode(data))
        for name in ("format", "Current", "PACK.json", "library.sqlite-wal"):
            extra = self.vault / name
            extra.write_bytes(b"unexpected")
            self.invoke("verify", self.vault, ok=False)
            extra.unlink()

    def test_unsafe_paths(self):
        self.build()
        tree = self.vault / "manifests"
        tree.rename(self.dir / "hidden")
        tree.symlink_to(self.dir / "hidden")
        self.invoke("verify", self.vault, ok=False)
        self.invoke("read", self.vault, self.id, ok=False)
        os.link(self.single, self.dir / "copy")
        self.invoke("extract", self.single, ok=False)
        fifo = self.dir / "fifo"
        os.mkfifo(fifo)
        self.invoke("extract", fifo, ok=False)


if __name__ == "__main__":
    unittest.main()
