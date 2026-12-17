#!/usr/bin/env python3
"""Interactive table regression in x11.py's private display and disposable vault."""

import json
import sqlite3
from contextlib import closing
from itertools import groupby, pairwise
from pathlib import Path
from time import sleep

from editor import EditorCase
from x11 import digest, main, require

MATERIALS = [
    ["优先级", "学习资料", "解决的问题", "建议时间", "费用"],
    [
        "S",
        "Agentic Engineering Patterns",
        "如何高质量地使用 Coding Agent",
        "3h",
        "免费",
    ],
    ["S", "Shape Up", "如何设计产品和控制需求", "5h", "免费"],
    ["S", "Refactoring UI", "如何设计专业的软件界面", "6h", "付费"],
    [
        "S",
        "Architecture Patterns with Python",
        "如何设计可维护的软件架构",
        "10h",
        "免费",
    ],
    ["A", "GOV.UK Usability Testing", "如何发现真实的用户体验问题", "2h", "免费"],
    ["S", "Harness Engineering", "如何让Agent持续稳定地开发复杂软件", "4h", "免费"],
]


class TableCase(EditorCase):
    def frame(self, label):
        self.run("xdotool", "mousemove", "--window", self.window, "160", "320")
        sleep(0.35)
        return self.shot(label).convert("RGB")

    def check_cells(self, label, rows=2, cols=2):
        # Locate the horizontal rules across the writing column. Read the
        # vertical dividers inside the blank top padding of the header.
        image = self.frame(label)
        p = image.load()
        ys = [
            y
            for y in range(140, image.height - 90)
            if 170 < p[620, y][1] < 238 and p[620, y] == p[910, y] == p[1240, y]
        ]
        require(len(ys) == rows + 1, f"{label}: row dividers {ys}")
        borders = {p[620, ys[0]], p[620, ys[1]]}
        xs = [x for x in range(550, 1300) if p[x, ys[0] + 5] in borders]
        require(len(xs) == cols + 1, f"{label}: column dividers {xs}")
        # Each cell must contain some ink, even if the table gets shorter.
        image = image.convert("L")
        cells = [
            image.crop((left + 2, top + 2, right - 2, bottom - 2))
            for top, bottom in pairwise(ys)
            for left, right in pairwise(xs)
        ]
        pixels = [sum(cell.histogram()[:160]) for cell in cells]
        require(min(pixels) > 8, f"{label}: missing cell content {pixels}")
        widths = [b - a for a, b in pairwise(xs)]
        height = ys[-1] - ys[0] + 1
        self.record["screenshots"][-1].update(
            cell_ink=pixels, column_widths=widths, table_height=height
        )
        if cols == 5:
            require(
                min(widths[1:3]) > max(widths[0], *widths[3:]),
                f"Expected wider text columns: {widths}",
            )
            # This fixture occupied 469 px when all five columns shared the
            # available 680 px equally.
            require(height < 400, f"Expected fewer wrapped lines, got {height}px")
        return xs, ys, [digest(cell.tobytes()) for cell in cells]

    def controls(self, label):
        # The popup can change width as columns are added or removed. Find
        # the four +/- buttons, Cancel and Save by their light-theme fills.
        frame = self.frame(label)
        for y in range(10, frame.height // 2):
            buttons = []
            x = 0
            line = frame.crop((0, y, frame.width, y + 1))
            for color, group in groupby(line.getdata()):
                width = len(list(group))
                if 16 <= width <= 80 and color in (
                    (232, 237, 231),  # +/- and Cancel
                    (246, 247, 242),  # disabled minus
                    (25, 101, 89),  # Save
                ):
                    buttons.append((x + width // 2, y + 8))
                x += width
            if len(buttons) == 6:
                # Expand / Restore is the text button just left of Cancel.
                cancel_x, center_y = buttons[-2]
                buttons.insert(-2, (cancel_x - 42, center_y))
                self.record["screenshots"][-1]["toolbar_span"] = (
                    buttons[-1][0] - buttons[0][0]
                )
                return buttons
        raise AssertionError(f"{label}: table controls missing or clipped")

    def check_table(self, step, rev, expected, title="Test"):
        source, objects = self.snapshot(step, rev)
        require(source == title + "\n(tbl)", "Table edit changed the parent text")
        require(len(objects) == 1, "Table object lost")
        rows = objects[0]["kind"]["Table"]["rows"]
        result = [
            ["" if cell["is_placeholder"] else cell["text"] for cell in row]
            for row in rows
        ]
        require(result == expected, f"{step}: {result!r} != {expected!r}")
        self.record["checks"][-1]["rows"] = result
        return objects[0]["id"]

    def grid(self):
        self.record["table_script_sha256"] = digest(Path(__file__).read_bytes())
        self.seed("Test")
        blank = [[""] * 3] * 4
        saved = [["City", "Days"], ["Chengdu", "4"]]
        with self.open():
            self.key("End", "Return", "slash", *["Down"] * 5, "Return")
            sleep(0.3)
            self.shot("insert")
            table = self.check_table("insert", 3, blank)
            self.key("ctrl+shift+Up", "ctrl+shift+Up", "ctrl+shift+Left")
            self.type_text("City")
            self.key("Tab")
            self.type_text("Days")
            self.key("Tab", "Tab", "4", "shift+Tab")
            self.type_text("Chengdu")
            sleep(0.3)
            self.shot("draft")
            self.check_table("draft", 3, blank)
            self.key("ctrl+Return")
            self.check_table("save", 4, saved)
            cells = self.check_cells("saved")
            self.key("ctrl+z")
            self.check_table("undo", 5, blank)
            self.key("ctrl+shift+z")
            self.check_table("redo", 6, saved)
        with self.open():
            require(self.check_cells("reopened") == cells, "Cell rendering changed")
            require(self.check_table("reopen", 6, saved) == table, "Identity changed")
            xs, ys, _ = cells
            target = ((xs[1] + xs[2]) // 2, (ys[1] + ys[2]) // 2)
            self.click(*target)
            self.shot("clicked")
            self.key("5", "ctrl+Return")
            self.check_table("edit-cell", 7, [["City", "Days"], ["Chengdu", "45"]])
            self.key("ctrl+z")
            self.check_table("undo-edit", 8, saved)
            self.key("F2", "ctrl+shift+Down", "ctrl+shift+Right", "Escape")
            self.check_table("cancel", 8, saved)
            self.click(*target)
            self.click(*self.controls("remove-row")[0])
            self.click(*self.controls("remove-column")[2])
            self.click(*self.controls("minimum")[-1])
            self.check_table("buttons", 9, [["City"]])
            self.key("F2", "Tab")
            self.type_text("Chengdu")
            self.check_table("tab-draft", 9, [["City"]])
            self.key("ctrl+Return")
            self.check_table("tab-append", 10, [["City"], ["Chengdu"]])
            self.check_cells("tab-preview", rows=2, cols=1)
            self.key("ctrl+z")
            self.check_table("undo-tab-append", 11, [["City"]])

    def sample(self):
        self.record["table_script_sha256"] = digest(Path(__file__).read_bytes())
        # Seed the screenshot-sized table in this case's private vault only.
        # The CLI accepts plain text, so bind the table to its marker before
        # the GUI opens the sheet for the first time.
        title = "学习计划"
        source = title + "\n(tbl)"
        self.seed(source)
        # Long links must not inflate the grid or disappear on save.
        materials = [row.copy() for row in MATERIALS]
        for i, row in enumerate(materials[1:], 1):
            dest = (
                f"https://example.org/materials/engineering/reading_list/part_{i}"
                if i % 2
                else f"../学习资料/工程实践 (第二版)/参考文章_{i}.md"
            )
            row[1] = f"[{row[1]}]({dest})"
        rows = [
            [{"text": text, "is_placeholder": False} for text in row]
            for row in materials
        ]
        obj = {
            "id": "sample",
            "start": len((title + "\n").encode()),
            "end": len(source.encode()),
            "kind": {"Table": {"caption": "", "rows": rows}},
        }
        raw = json.dumps([obj], ensure_ascii=False, separators=(",", ":"))
        checksum = digest(source.encode() + b"\0" + raw.encode())
        with closing(sqlite3.connect(self.db)) as db, db:
            changed = db.execute(
                "UPDATE checkpoints SET objects_json=?,checksum=? WHERE source=?",
                (raw, checksum, source),
            )
            require(changed.rowcount == 1, "Sample checkpoint missing")
        (self.vault / "preferences.json").write_text('{"chinese":true}')
        with self.open():
            xs, ys, _ = self.check_cells("initial", 7, 5)
            self.click((xs[3] + xs[4]) // 2, (ys[1] + ys[2]) // 2)
            buttons = self.controls("editing")
            require(
                buttons[-1][0] - buttons[0][0] > 600, "Table editor still too narrow"
            )
            # Edit the middle of '3h'. Up and Down must not leave this cell.
            self.key("Tab", "shift+Tab", "Up", "End", "Left", "Left", "Right", "period")
            edited = self.controls("edited")
            self.click(*edited[-3])
            expanded = self.controls("expanded")
            require(
                expanded[0][0] < 100 and expanded[-1][0] > 1260,
                f"Expanded dialog did not span the window: {expanded}",
            )
            self.click(*expanded[-3])
            require(self.controls("restored") == edited, "Dialog did not restore")
            # The caret between '.' and 'h' must survive both layout changes.
            self.key("5", "Down", "Home", "Delete", "4")
            self.check_table("private-draft", 0, materials, title)
            self.resize(900, 600)
            self.controls("small-window")
            self.key("ctrl+Return")
            updated = [row.copy() for row in materials]
            updated[1][3] = "4.5h"
            self.check_table("saved", 1, updated, title)
            self.resize(1360, 840)
            self.check_cells("after-save", 7, 5)
            self.click((xs[-2] + xs[-1]) // 2, (ys[-2] + ys[-1]) // 2)
            self.controls("last-cell")
            self.key("Tab", "A")
            self.controls("next-row")
            self.key("ctrl+Return")
            self.check_table("tab-saved", 2, updated + [["A", "", "", "", ""]], title)


if __name__ == "__main__":
    raise SystemExit(main(TableCase, ("grid", "sample")))
