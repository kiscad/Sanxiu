#!/usr/bin/env python3
"""Keyboard and restart checks in a 640×480 Writer with a deep temporary vault.

Usage follows x11.py. Requires Xvfb, Pillow with XCB, D-Bus and xdotool.
"""

import json
from pathlib import Path
from time import sleep

from PIL import Image, ImageChops
from x11 import Case, digest, main, require


class LongPath(Case):
    def __init__(self, *args):
        super().__init__(*args)
        self.record["long_path_sha256"] = digest(Path(__file__).read_bytes())
        for index in range(5):
            self.vault /= f"第{index + 1:02}章 沿海航线与岛屿调查资料 Coastal observations and manuscripts"
        self.vault.mkdir(parents=True, mode=0o700)
        self.env["WRITER_DATA_DIR"] = str(self.vault)
        self.db = self.vault / "library.sqlite"

    def resize(self, _width, _height):
        super().resize(640, 480)

    def check(self, label, expected, revisions):
        self.expect(label, expected)
        result = self.record["checks"][-1]
        result["expected_revs"] = revisions
        result["ok"] &= result["head_revs"] == revisions
        require(result["ok"], f"Wrong revision after {label}")

    def capture(self, label, *keys):
        if keys:
            self.key(*keys)
        sleep(0.35)
        return self.shot(label)

    def compare(self, label, a, b, rect, same=False):
        pixels = ImageChops.difference(a.crop(rect), b.crop(rect)).convert("L")
        n = sum(pixels.histogram()[24:])
        ok = n == 0 if same else n > 100
        self.record["checks"].append({"step": label, "changed_pixels": n, "ok": ok})
        require(ok, label)

    def caret(self, label, frame):
        # The focused editor paints a 2 px #145e55 bar. Exclude chrome and
        # incidental coloured text pixels, and require a near-full-height bar.
        body = frame.crop((0, 48, 628, frame.height - 8)).convert("RGB")
        matched = ImageChops.difference(
            body, Image.new("RGB", body.size, "#145e55")
        ).point(lambda d: 255 if d <= 2 else 0)
        red, green, blue = matched.split()
        mask = ImageChops.darker(ImageChops.darker(red, green), blue)
        box = mask.getbbox()
        if box:
            x, y, right, bottom = box
            box = [x, y + 48, right, bottom + 48]
        ok = bool(
            box
            and 1 <= right - x <= 3
            and bottom - y >= 16
            and mask.histogram()[255] == (right - x) * (bottom - y)
        )
        self.record["checks"].append({"step": label, "caret_bounds": box, "ok": ok})
        require(ok, f"Missing editor caret at {label}")
        return box

    def compact(self):
        titles = [
            "潮汐与洋流 "
            + "第七次春季野外考察的潮汐记录与港口观察日志 " * 10
            + "第一册",
            "Coastal observations "
            + "Field notes from the lighthouse on the island " * 7
            + "windward",
        ]
        texts = [f"# {titles[0]}\n甲稿正文。", f"# {titles[1]}\nSecond sheet."]
        self.seed(*texts)
        path_len = len(str(self.vault).encode())
        require(path_len > 395 and self.db.is_file(), "Missing deep temporary database")
        self.record["vault_bytes"] = path_len
        self.record["title_chars"] = list(map(len, titles))
        prefs = self.vault / "preferences.json"
        with self.open():
            original = self.capture("chinese", "F10", "Up", "Up", "Up", "Return")
            saved = json.loads(prefs.read_text())
            require(saved["chinese"], "Language was not changed")
            dialog = self.capture("preferences", "ctrl+comma")
            self.compare("dialog_visible", original, dialog, (32, 56, 604, 420))
            start = self.capture("path_start", *["Tab"] * 7, "Home")
            end = self.capture("path_end", "End")
            self.compare("long_field_scrolled", start, end, (25, 120, 600, 410))
            self.key("ctrl+a", "z")
            self.capture("uncommitted")
            restored = self.capture("cancel_preferences", "Escape")
            self.compare(
                "restore_heading", original, restored, (126, 0, 500, 45), same=True
            )
            require(
                json.loads(prefs.read_text()) == saved, "Cancel changed preferences"
            )
            self.check("cancel_path", texts, [0, 0])
            self.key("ctrl+End", "x")
            texts[0] += "x"
            self.check("first_edit", texts, [1, 0])
            self.key("ctrl+o")
            self.type_text("windward")
            self.capture("quick_open")
            self.check("query_isolated", texts, [1, 0])
            self.key("Escape", "y")
            texts[0] += "y"
            self.check("edit_after_cancel", texts, [2, 0])
            self.key("ctrl+o", "ctrl+a")
            self.type_text("windward")
            self.key("Return")
            self.capture("english")
            self.key("k")
            self.check(
                "hit_in_title", [texts[0], texts[1].replace("windward", "k")], [2, 1]
            )
            self.key("ctrl+z")
            self.check("undo_preserves_title", texts, [2, 2])
            self.key("ctrl+End", "z")
            texts[1] += "z"
            self.check("second_edit", texts, [2, 3])
            before = self.capture("before_restart")
            previous = self.caret("caret_before_restart", before)
        with self.open():
            self.check("restart", texts, [2, 3])
            require(
                json.loads(prefs.read_text()) == saved, "Vault settings not restored"
            )
            after = self.capture("reopened")
            self.compare("restore_titlebar", before, after, (0, 0, 640, 45), same=True)
            reopened = self.caret("caret_on_restart", after)
            require(reopened == previous, "Caret moved on restart")
            # A restored caret should receive text without a positioning key.
            self.key("q")
            texts[1] += "q"
            self.check("restart_focus", texts, [2, 4])
            edited = self.capture("after_first_key")
            advanced = self.caret("caret_after_first_key", edited)
            require(
                advanced[0] > reopened[0] and advanced[1] == reopened[1],
                "First key moved the viewport or failed to advance the caret",
            )
            viewport = (0, 48, 628, 432)
            self.record["viewport_change_on_restart"] = sum(
                ImageChops.difference(before.crop(viewport), after.crop(viewport))
                .convert("L")
                .histogram()[24:]
            )
            require(
                self.record["viewport_change_on_restart"] == 0,
                "Restored text area differs from the last frame before closing",
            )
            self.record["viewport_change_on_first_edit"] = sum(
                ImageChops.difference(after.crop(viewport), edited.crop(viewport))
                .convert("L")
                .histogram()[24:]
            )
        self.check("closed", texts, [2, 4])


if __name__ == "__main__":
    raise SystemExit(main(LongPath, ("compact",)))
