#!/usr/bin/env python3
"""Interactive table regression in x11.py's private display and disposable vault."""

from pathlib import Path
from time import sleep

from editor import EditorCase
from x11 import digest, main, require


class TableCase(EditorCase):
    def check_cells(self, label):
        # Exclude the source marker, borders and caret. Each saved cell must
        # contain ink in the editor itself, including after restarting Writer.
        image = self.shot(label).convert("L")
        cells = [
            image.crop((x, y, x + 100, y + 29)) for y in (156, 190) for x in (598, 938)
        ]
        pixels = [sum(cell.histogram()[:160]) for cell in cells]
        require(min(pixels) > 8, f"{label}: missing cell content {pixels}")
        self.record["screenshots"][-1]["cell_ink"] = pixels
        return [cell.tobytes() for cell in cells]

    def check_table(self, step, rev, expected):
        source, objects = self.snapshot(step, rev)
        require(source == "Test\n(tbl)", "Table edit changed the parent text")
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
            self.key("Right")
            self.type_text("Days")
            self.key("Down", "4", "Left")
            self.type_text("Chengdu")
            sleep(0.3)
            self.shot("draft")
            self.check_table("draft", 3, blank)
            self.key("ctrl+Return")
            self.check_table("save", 4, saved)
            sleep(0.4)
            cells = self.check_cells("saved")
            self.key("ctrl+z")
            self.check_table("undo", 5, blank)
            self.key("ctrl+shift+z")
            self.check_table("redo", 6, saved)
        with self.open():
            require(self.check_cells("reopened") == cells, "Cell rendering changed")
            require(self.check_table("reopen", 6, saved) == table, "Identity changed")
            self.click(968, 206)
            self.shot("clicked")
            self.key("5", "ctrl+Return")
            self.check_table("edit-cell", 7, [["City", "Days"], ["Chengdu", "45"]])
            self.key("ctrl+z")
            self.check_table("undo-edit", 8, saved)
            self.key("F2", "ctrl+shift+Down", "ctrl+shift+Right", "Escape")
            self.check_table("cancel", 8, saved)
            self.click(968, 206)
            self.click(997, 127)  # delete current row
            self.click(1138, 127)  # delete current column
            self.shot("minimum")
            self.click(1308, 127)  # save
            self.check_table("buttons", 9, [["City"]])


if __name__ == "__main__":
    raise SystemExit(main(TableCase, ("grid",)))
