#!/usr/bin/env python3
"""Offline reading and note isolation under a private X11 session."""

import base64
import json
import os
import sqlite3
from contextlib import closing
from io import BytesIO
from time import monotonic, sleep
from unittest.mock import patch

from PIL import Image, ImageGrab
from x11 import Case, main, require


class Reading(Case):
    def check_image(self, frame):
        pixels = sum(
            1
            for red, green, blue in frame.convert("RGB").getdata()
            if abs(red - 53) < 4 and abs(green - 125) < 4 and abs(blue - 112) < 4
        )
        require(pixels > 5000, "Image missing from offline view")
        self.record["checks"].append(
            {"step": "local_image", "pixels": pixels, "ok": True}
        )

    def capture(self):
        note = "My study notebook"
        self.seed(note)
        (self.vault / "preferences.json").write_text(
            json.dumps({"chinese": True, "theme": "light", "continuous_mode": False})
        )
        picture = BytesIO()
        Image.new("RGB", (600, 160), "#357d70").save(picture, format="PNG")
        body = {
            "url": "https://example.org/design",
            "title": "从留白开始设计阅读界面",
            "author": "林晴",
            "scope": "full",
            "note": "留意图中的阅读顺序",
            "blocks": [
                {"kind": "heading", "text": "一个简短的对照", "level": 2},
                {
                    "kind": "paragraph",
                    "text": "The reader needs space to think. 留白让视线先到正文，让读者有片刻思考。",
                },
                {
                    "kind": "image",
                    "text": "图一 · 原设色",
                    "image": base64.b64encode(picture.getvalue()).decode(),
                },
                {"kind": "code", "text": "fn area() {\n    let space = 12;\n}"},
            ],
        }
        receipt = json.loads(
            self.run(self.binary, "capture", "save", stdin=json.dumps(body))
        )
        require(receipt["saved_images"] == 1, "image not saved")
        with self.open():
            self.shot("start")
            self.key("F10", *(["Up"] * 10), "Return")
            sleep(0.7)
            self.shot("inbox")
            self.key("Return")
            sleep(0.8)
            self.check_image(self.shot("read"))
            self.click(1215, 24)
            self.shot("split")
            self.click(1215, 24)
            self.click(1298, 25)
            self.shot("details")
            self.key("Escape")
            sleep(0.35)
            self.click(623, 512)
            self.check_image(self.shot("zoom"))
            self.key("Escape")
            sleep(0.4)
            self.key("Delete", "ctrl+v", "ctrl+z")
            self.expect("protected", [note])
            self.key("ctrl+f")
            self.type_text("needs space")
            self.key("Return")
            sleep(0.4)
            self.shot("select")
            self.key("ctrl+Return")
            deadline = monotonic() + 12
            with closing(
                sqlite3.connect(self.vault / "capture-v1/catalog.sqlite")
            ) as db:
                while (
                    db.execute(
                        "SELECT count(*) FROM anchors WHERE citation AND confirmed"
                    ).fetchone()[0]
                    != 1
                ):
                    require(monotonic() < deadline, "unconfirmed anchor")
                    sleep(0.1)
            sleep(0.25)
            self.shot("cited")
            self.key("Escape", "Escape")
            sleep(0.4)
            self.shot("back")
            stored = self.rows()[0][-1]
            require(
                "writer-local://citation/" in stored
                and "> needs space" in stored
                and note in stored,
                "citation missing",
            )
            require(
                "留意图中的阅读顺序" not in stored and "let space" not in stored,
                "overquoted source",
            )

            self.key("ctrl+z")
            self.expect("one_undo", [note])
            self.key("ctrl+shift+z")
            self.expect("redo", [stored])
        with closing(sqlite3.connect(self.db)) as db:
            sheet = db.execute("SELECT id FROM sheets WHERE deleted=0").fetchone()[0]
        for command in [
            ("read-note", sheet),
            ("read-note", sheet, "--json"),
            ("export", sheet),
        ]:
            output = self.run(self.binary, *command)
            require(
                "needs space" in output and "林晴" in output, "missing citation text"
            )
            require(
                not any(
                    value in output
                    for value in (
                        "writer-local://citation/",
                        "留意图中的阅读顺序",
                        "let space",
                    )
                ),
                "private data leaked",
            )
        self.record["checks"].append({"step": "single_note_exports", "ok": True})
        # Change the public page without moving the quotation's original anchor.
        body["blocks"][1]["text"] = "A later edition has different wording."
        changed = json.loads(
            self.run(self.binary, "capture", "save", stdin=json.dumps(body))
        )
        require(
            receipt["source_id"] == changed["source_id"]
            and receipt["revision_id"] != changed["revision_id"],
            "version lost",
        )
        with self.open():
            self.shot("restart")
            self.click(768, 254, modifier="ctrl")
            sleep(0.45)
            self.check_image(self.shot("return"))
            self.resize(1024, 768)
            self.shot("medium")
            self.resize(640, 480)
            self.shot("narrow")
            self.key("ctrl+period")
            sleep(0.4)
            self.shot("immersive")
            self.key("Escape", "Escape")
            self.expect("unchanged", [stored])
        (self.vault / "preferences.json").write_text(
            json.dumps({"chinese": True, "theme": "dark", "continuous_mode": False})
        )
        with self.open():
            self.click(82, 286)
            sleep(0.35)
            self.shot("dark-inbox")
            self.key("ctrl+n")
            sleep(0.3)
            self.shot("form")
            self.type_text("https://example.org/later")
            self.key("ctrl+Return")
            # While the commit is pending the composer intentionally ignores
            # Escape and Ctrl+W. Wait for the reader controls to be painted.
            deadline = monotonic() + 12
            x, y, width, _ = self.geometry()
            area = (x + width - 435, y + 6, x + width - 5, y + 46)
            with patch.dict(os.environ, self.env, clear=True):
                while True:
                    toolbar = ImageGrab.grab(area, xdisplay=self.env["DISPLAY"])
                    if sum(toolbar.convert("L").histogram()[135:]) > 100:
                        break
                    require(monotonic() < deadline, "link reader did not appear")
                    sleep(0.1)
            self.shot("link")
            self.key("Escape", "Escape")
            self.expect("back_after_link", [stored])
        rows = json.loads(self.run(self.binary, "capture", "list"))
        require(
            len(rows) == 2 and rows[0]["scope"] == "link", "URL must remain link only"
        )
        self.record["checks"].append({"step": "manual_link", "ok": True})

    def supplement(self):
        """An X link becomes a discussion without creating another source."""
        self.seed("Private notebook")
        (self.vault / "preferences.json").write_text(
            json.dumps({"chinese": True, "theme": "light", "continuous_mode": False})
        )
        url = "https://x.com/author/status/1234"
        original = json.loads(
            self.run(
                self.binary,
                "capture",
                "save",
                stdin=json.dumps({"url": url, "scope": "link"}),
            )
        )
        with self.open():
            self.key("F10", *(["Up"] * 10), "Return")
            sleep(0.65)
            self.key("Return")
            sleep(0.6)
            self.shot("link")
            self.click(382, 248)
            self.type_text("The shortcut has a gate.")
            self.click(374, 246)
            self.type_text("River")
            self.click(709, 470)
            self.type_text("Only open before sunset.")
            self.click(758, 470)
            self.type_text("Take the longer route at night.")
            self.click(380, 245)
            self.type_text("Brook")
            self.shot("reply")
            self.click(330, 150)
            self.shot("index")
            self.key("Escape")
            self.click(590, 567)
            self.key("ctrl+Return")
            sleep(0.8)
            self.shot("saved")
            self.key("Escape", "Escape")
            sleep(0.5)
            self.expect("protected", ["Private notebook"])
        sources = json.loads(self.run(self.binary, "capture", "list"))
        require(
            len(sources) == 1 and sources[0]["source_id"] == original["source_id"],
            "link and supplement split",
        )
        require(
            sources[0]["versions"] == 2 and sources[0]["scope"] == "full",
            "did not preserve both scopes",
        )
        old = json.loads(
            self.run(
                self.binary,
                "capture",
                "show",
                original["source_id"],
                original["revision_id"],
            )
        )
        require(
            old["summary"]["scope"] == "link" and old["blocks"] == [],
            "link overwritten",
        )
        current = json.loads(
            self.run(self.binary, "capture", "show", original["source_id"])
        )
        blocks = current["blocks"]
        require(
            [(b["author"], b["relation"]) for b in blocks]
            == [("River", "original"), ("River", "continuation"), ("Brook", "reply")],
            "broken thread",
        )
        require(
            blocks[1]["parent_id"] == blocks[0]["post_id"]
            and blocks[2]["parent_id"] == blocks[1]["post_id"],
            "wrong parent",
        )
        require(blocks[1]["text"] == "Only open before sunset.", "lost qualifier")
        self.record["checks"].append({"step": "link_to_three_posts", "ok": True})

    def paragraph(self):
        """Jump to a sentence far inside one block. Recover its line, not just block 0."""
        self.seed("Long-form reading")
        (self.vault / "preferences.json").write_text(
            json.dumps({"chinese": True, "theme": "light", "continuous_mode": False})
        )
        before = "".join(
            f"第 {i} 次测量需要核对当时的条件。Look for repeated observations. "
            for i in range(120)
        )
        body = before + "Further reading in the evening. " + before[:2300]
        target = len(before.encode())
        receipt = json.loads(
            self.run(
                self.binary,
                "capture",
                "save",
                stdin=json.dumps({"title": "同段续读", "scope": "full", "text": body}),
            )
        )

        offsets = []

        def check_offset(label):
            article = json.loads(self.run(self.binary, "capture", "show", receipt["source_id"]))
            row = article["summary"]
            require(len(article["blocks"]) == 1, "expected one long block")
            require(row["state"] == "reading" and row["block"] == 0, "unexpected block")
            offset = row["offset"]
            require(abs(offset - target) < 350, f"wrong line: {offset} vs {target}")
            body.encode()[:offset].decode()
            offsets.append(offset)
            self.record["checks"].append({"step": label, "offset": offset, "expected": target, "ok": True})

        for restart in (False, True):
            with self.open():
                self.key("F10", *(["Up"] * 10), "Return")
                sleep(0.65)
                self.key("Return")
                sleep(0.9)
                if not restart:
                    self.key("ctrl+f")
                    self.type_text("Further reading")
                    self.key("Return")
                    sleep(0.8)
                    image = self.shot("line").convert("RGB").crop((320, 54, 1040, 775))
                    highlighted = sum(
                        count for count, (r, g, b) in image.getcolors(image.width * image.height)
                        if abs(r - 199) < 4 and abs(g - 227) < 4 and abs(b - 218) < 4
                    )
                    require(highlighted > 900, "found sentence is not visible")
                else:
                    self.shot("restored-line")
                self.key("Escape", "Escape")
                sleep(0.4)
                self.expect("protected", ["Long-form reading"])
            check_offset("reopened" if restart else "search")
        require(offsets[0] == offsets[1], f"line drifted after restart: {offsets}")

    def gallery(self):
        self.seed("Gallery test")
        (self.vault / "preferences.json").write_text(
            json.dumps({"chinese": True, "theme": "light", "continuous_mode": False})
        )
        blocks = []
        for i in range(30):
            picture = BytesIO()
            # Only the penultimate plate has the target colour.
            colour = "#357d70" if i == 28 else (140 + i, 120, 120)
            Image.new("RGB", (640, 200), colour).save(picture, format="PNG")
            blocks.extend(
                [
                    {"kind": "paragraph", "text": "一段图片的上下文。" * 100},
                    {"kind": "heading", "text": f"Plate {i + 1}", "level": 2},
                    {
                        "kind": "image",
                        "text": f"图 {i + 1}",
                        "image": base64.b64encode(picture.getvalue()).decode(),
                    },
                ]
            )
        receipt = json.loads(
            self.run(
                self.binary,
                "capture",
                "save",
                stdin=json.dumps(
                    {"title": "图文阅读测试", "scope": "full", "blocks": blocks}
                ),
            )
        )
        require(receipt["saved_images"] == 30, "incomplete gallery")
        with self.open():
            self.key("F10", *(["Up"] * 10), "Return")
            sleep(0.65)
            self.key("Return")
            sleep(0.85)
            self.key("ctrl+f")
            self.type_text("Plate 29")
            self.key("Return")
            sleep(0.9)
            self.check_image(self.shot("find"))
            self.key("Escape", "Escape")
            sleep(0.4)
            self.expect("returned_to_note", ["Gallery test"])
        with self.open():
            self.key("F10", *(["Up"] * 10), "Return")
            sleep(0.65)
            self.key("Return")
            sleep(1)
            self.check_image(self.shot("resume"))
            self.key("Escape", "Escape")
            sleep(0.4)
            self.expect("returned_to_note", ["Gallery test"])


if __name__ == "__main__":
    raise SystemExit(main(Reading, ("capture", "gallery", "supplement", "paragraph")))
