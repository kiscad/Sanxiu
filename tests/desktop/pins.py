#!/usr/bin/env python3
"""Pin in a real group by icon, shortcut and menu. Measure order and state after restart."""

import json
import sqlite3
from contextlib import closing
from pathlib import Path
from time import sleep

from x11 import Case, digest, main, require


class Pins(Case):
    @staticmethod
    def y(row):
        return 105 + row * 76

    def marker(self, frame, row):
        y = self.y(row)
        pixels = frame.crop((454, y - 8, 473, y + 9)).convert("RGB")
        # Check contrast against the card. A selected row uses light ink on teal.
        lo, hi = pixels.convert("L").getextrema()
        return hi - lo > 75

    def inspect(self, label, titles, pinned):
        self.run("xdotool", "mousemove", "--window", self.window, "905", "516")
        sleep(0.34)
        frame = self.shot(label)
        with closing(sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True)) as db:
            actual = db.execute(
                """SELECT i.title,p.slot IS NOT NULL FROM sheets s
                JOIN sheet_index i ON s.id=i.sheet_id
                LEFT JOIN sheet_pins p ON p.sheet_id=s.id AND p.group_id=s.group_id
                WHERE s.deleted=0 ORDER BY p.slot IS NULL,s.manual_order,s.created_at,s.rowid"""
            ).fetchall()
        flags = [i < pinned for i in range(len(titles))]
        expected = list(zip(titles, flags, strict=True))
        icons = [self.marker(frame, i) for i in range(len(titles))]
        ok = icons == flags and actual == expected
        self.record["checks"].append(
            {
                "step": label,
                "icons": icons,
                "expected": flags,
                "order_matches": actual == expected,
                "ok": ok,
            }
        )
        require(ok, f"{label} order={actual}, icons={icons}, expected={expected}")
        return frame

    def drag_to(self, a, b):
        self.run(
            "xdotool",
            "mousemove",
            "--window",
            self.window,
            "360",
            str(self.y(a)),
            "mousedown",
            "1",
        )
        try:
            step = 1 if b > a else -1
            for y in range(self.y(a) + step * 10, self.y(b) + step, step * 11):
                self.run("xdotool", "mousemove", "--window", self.window, "360", str(y))
                sleep(0.055)
        finally:
            self.run("xdotool", "mouseup", "1")

    def pins(self):
        self.record["driver_sha256"] = digest(Path(__file__).read_bytes())
        (self.vault / "preferences.json").write_text(json.dumps({"chinese": True}))
        names = ["笔记", "学术", "推导", "安排", "大纲"]
        sheets = [
            "笔记\n日常随记",
            "学术\n文献综述",
            "推导\n三角形",
            "安排\n书单",
            "大纲\n项目",
        ]
        a, b, c, d, e = names
        self.seed(*sheets)
        with self.open():
            self.inspect("before", names, 0)
            self.click(464, self.y(2))
            self.inspect("icon", [c, a, b, d, e], 1)
            self.click(350, self.y(1))
            self.key("ctrl+p")
            self.inspect("shortcut", [a, c, b, d, e], 2)
            self.click(350, 338, button=3)
            self.shot("menu")
            self.click(390, 475)
            full = self.inspect("three", [a, c, d, b, e], 3)
            self.click(464, self.y(4))
            limit = self.inspect("limit", [a, c, d, b, e], 3)
            box = (1068, 752, 1348, 798)
            require(
                full.crop(box).tobytes() != limit.crop(box).tobytes(),
                "Missing three-pin warning",
            )
            self.drag_to(2, 0)
            self.inspect("drag", [d, a, c, b, e], 3)
            self.key("ctrl+z")
            self.inspect("undo", [a, c, d, b, e], 3)
            self.drag_to(4, 1)
            self.inspect("boundary", [a, c, d, b, e], 3)
            self.expect("unchanged", sheets)
            self.key("ctrl+n")
            self.type_text("new")
            self.expect("draft", ["new", *sheets])
            self.inspect("prepend", [a, c, d, "new", b, e], 3)
        with self.open():
            self.inspect("reopen", [a, c, d, "new", b, e], 3)
            self.click(464, self.y(1))
            self.inspect("unpin", [a, d, "new", b, c, e], 2)
            self.click(464, self.y(5))
            self.inspect("reuse", [a, d, e, "new", b, c], 3)
            self.expect("saved", ["new", *sheets])


if __name__ == "__main__":
    raise SystemExit(main(Pins, ("pins",)))
