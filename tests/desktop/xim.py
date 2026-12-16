#!/usr/bin/env python3
"""Verify real Fcitx5 XIM input in Writer within x11.py's private Xvfb and D-Bus."""

import json
import sqlite3
from pathlib import Path
from subprocess import CalledProcessError
from time import monotonic, sleep

from PIL import ImageChops
from x11 import Case, digest, main, process, require

PROFILE = """[Groups/0]
Name=Default
Default Layout=us
DefaultIM=pinyin

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=pinyin
Layout=

[GroupOrder]
0=Default
"""


class XimCase(Case):
    def input_window(self):
        try:
            return self.run(
                "xdotool", "search", "--onlyvisible", "--name", "^Fcitx5 Input Window$"
            )
        except CalledProcessError as e:
            if e.returncode == 1:
                return ""
            raise

    def popup(self, label, image):
        """Measure candidate origin and the blue insertion bar separately."""
        popup = self.input_window()
        require(
            popup and popup.isdecimal(),
            f"{label} expected one mapped Fcitx5 candidate window",
        )
        data = self.run("xdotool", "getwindowgeometry", "--shell", popup)
        geometry = dict(line.split("=", 1) for line in data.splitlines())
        ox, oy, _, _ = self.geometry()
        left, top = int(geometry["X"]) - ox, int(geometry["Y"]) - oy
        width, height = int(geometry["WIDTH"]), int(geometry["HEIGHT"])
        require(width > 160 and height >= 24, f"{label} candidate window too small")
        # The light-theme caret is a two-pixel vertical stroke. Restrict the
        # search to the article and first row of inline controls, excluding Save.
        pixels = image.load()
        points = [
            (x, y)
            for x in range(530, 1190)
            for y in range(86, 205)
            if pixels[x, y][:3] == pixels[x + 1, y][:3] == (37, 99, 235)
            and pixels[x, y + 10][:3] == pixels[x + 1, y + 10][:3] == (37, 99, 235)
        ]
        require(points, f"{label} cannot locate the insertion bar")
        caret_x, last_y = points[-1]
        caret_bottom = last_y + 11
        dx, dy = left - caret_x, top - caret_bottom
        # Report positioning separately. A stale XIM spot can coexist with
        # correct composition, object isolation and durable commits.
        self.record.setdefault("candidate_positions", []).append(
            {
                "step": label,
                "caret_bottom": [caret_x, caret_bottom],
                "popup": [left, top, width, height],
                "offset": [dx, dy],
                "near_caret": abs(dx) <= 5 and -2 <= dy <= 22,
            }
        )

    def snapshot(self, label, revision, text, note=None, cells=None):
        sleep(0.38)
        image = self.shot(label)
        if label in ("preedit", "pre-cancel", "note-preedit", "table-preedit"):
            self.popup(label, self.before_composition)
        else:
            self.before_composition = image
        deadline = monotonic() + 4
        while True:
            with sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True) as db:
                rows = db.execute("""
                    SELECT s.head_rev,c.source,c.objects_json
                    FROM sheets s JOIN checkpoints c ON c.sheet_id=s.id
                    AND c.rev=s.head_rev WHERE NOT s.deleted
                """).fetchall()
            if (rows and rows[0][0] >= revision) or monotonic() > deadline:
                break
            sleep(0.05)
        require(len(rows) == 1, f"{label} expected one live sheet")
        head, source, raw = rows[0]
        objects = [obj["kind"] for obj in json.loads(raw)]
        require(
            len(objects) == int(note is not None) + int(cells is not None),
            f"{label} unexpected number of inline objects",
        )
        actual_note = objects[0]["Footnote"]["body"]["source"] if objects else None
        actual_cells = None
        if cells is not None:
            actual_cells = [c["text"] for c in objects[1]["Table"]["rows"][0][:2]]
        expected = revision, text, note, cells
        actual = head, source, actual_note, actual_cells
        self.record["checks"].append(
            {
                "step": label,
                "head": head,
                "objects": len(objects),
                "expected_sha256": digest(json.dumps(expected).encode()),
                "actual_sha256": digest(json.dumps(actual).encode()),
                "ok": actual == expected,
            }
        )
        require(
            actual == expected,
            f"{label} mismatch at revision {head}, expected {revision}",
        )
        return image

    def pinyin(self, active):
        target = "pinyin" if active else "keyboard-us"
        deadline = monotonic() + 5
        while True:
            require(
                "XIMClientError"
                not in (self.root / "console.log").read_text(errors="replace"),
                "XIMClientError during the Writer/Fcitx5 session",
            )
            self.run("fcitx5-remote", *(["-s", "pinyin"] if active else ["-c"]))
            sleep(0.3)
            name = self.run("fcitx5-remote", "-n")
            if name == target:
                return
            require(
                monotonic() < deadline, f"IME switch to {target} failed, active {name}"
            )

    def xim(self):
        self.env.update(XMODIFIERS="@im=fcitx")
        config = Path(self.env["XDG_CONFIG_HOME"]) / "fcitx5"
        config.mkdir()
        (config / "profile").write_text(PROFILE)
        self.record.update(
            driver_sha256=digest(Path(__file__).read_bytes()),
            input="XIM @im=fcitx",
            profile_sha256=digest(PROFILE.encode()),
        )
        with process(["fcitx5", "--disable=cloudpinyin"], self.env, self.root) as ime:
            deadline = monotonic() + 8
            while "@server=fcitx" not in self.run("xprop", "-root", "XIM_SERVERS"):
                require(ime.poll() is None and monotonic() < deadline, "No XIM server")
                sleep(0.1)
            self.record["checks"].append({"step": "xim_server", "ok": True})
            self.seed("abc")
            with self.open():
                self.key("End")
                self.pinyin(True)
                self.snapshot("before", 0, "abc")
                self.type_text("nihao")
                self.snapshot("preedit", 0, "abc")
                self.key("space")
                text = "abc你好"
                committed = self.snapshot("commit", 1, text)
                self.type_text("zhong")
                self.snapshot("pre-cancel", 1, text)
                self.key("Escape")
                cancelled = self.snapshot("cancelled", 1, text)
                restored = ImageChops.difference(
                    committed.convert("RGB"), cancelled.convert("RGB")
                ).crop((540, 85, 1330, 305))
                require(restored.getbbox() is None, "Escape left a visible IME draft")
                self.record["checks"].append(
                    {"step": "cancel_restores_pixels", "ok": True}
                )
                self.pinyin(False)
                self.click(1081, 817)
                text += "(fn)"
                self.snapshot("note", 2, text, "")
                self.pinyin(True)
                self.type_text("nihao")
                self.snapshot("note-preedit", 2, text, "")
                self.key("space")
                self.snapshot("note-draft", 2, text, "")
                self.pinyin(False)
                self.key("ctrl+Return")
                self.snapshot("note-saved", 3, text, "你好")
                self.key("Return", "slash", *["Down"] * 5, "Return")
                text += "\n(tbl)"
                self.snapshot("table", 6, text, "你好", ["示例1-1", "示例1-2"])
                self.pinyin(True)
                self.type_text("zhongwen")
                self.snapshot("table-preedit", 6, text, "你好", ["示例1-1", "示例1-2"])
                self.key("space")
                self.snapshot("table-draft", 6, text, "你好", ["示例1-1", "示例1-2"])
                self.pinyin(False)
                self.key("Tab", "x", "ctrl+Return")
                self.snapshot("table-saved", 7, text, "你好", ["中文", "x"])
            with self.open():
                self.snapshot("reopened", 7, text, "你好", ["中文", "x"])
                require(ime.poll() is None, "Fcitx5 exited before restart")
                self.key("End")
                self.pinyin(True)
                self.pinyin(False)
        positions = self.record["candidate_positions"]
        near = sum(p["near_caret"] for p in positions)
        self.record["near_caret_count"] = near
        print(f"XIM candidate windows near the caret: {near}/{len(positions)}")
        require(near == 4, "XIM candidate position did not follow the insertion bar")


if __name__ == "__main__":
    raise SystemExit(main(XimCase, ("xim",)))
