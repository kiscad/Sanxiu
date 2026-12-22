#!/usr/bin/env python3
"""R3-03, R3-08 and R3-09 in a private Xvfb. CLI follows x11.py."""

import json
import sqlite3
from time import monotonic, sleep

from x11 import Case, main, require


class EditorCase(Case):
    def snapshot(self, label, rev):
        """Wait for the head checkpoint, never an older row with matching text."""
        deadline = monotonic() + 5
        while True:
            with sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True) as db:
                rows = db.execute("""
                    SELECT s.head_rev,c.source,c.objects_json
                    FROM sheets s JOIN checkpoints c ON c.sheet_id=s.id
                    AND c.rev=s.head_rev WHERE NOT s.deleted
                """).fetchall()
            if (rows and rows[0][0] >= rev) or monotonic() > deadline:
                break
            sleep(0.05)
        require(len(rows) == 1, f"{label} expected one active sheet")
        recorded, source, raw = rows[0]
        objects = json.loads(raw)
        self.record["checks"].append(
            {
                "step": label,
                "rev": recorded,
                "length": len(source),
                "count": len(objects),
                "ok": recorded == rev,
            }
        )
        require(recorded == rev, f"{label} revision {recorded}, expected {rev}")
        return source, objects

    def open_note(self, label):
        # Locate the purple note badge inside the article, excluding chrome.
        frame = self.shot(label)
        # On a busy software renderer the window can be mapped before its
        # first presentation. Retry only an entirely black frame.
        deadline = monotonic() + 4
        attempt = 0
        while not frame.convert("RGB").getbbox() and monotonic() < deadline:
            sleep(0.2)
            attempt += 1
            frame = self.shot(f"{label}-paint-{attempt}")
        roi = frame.crop((560, 140, 1180, 245))

        def purple(color):
            r, g, b = color[:3]
            return max(abs(r - 108), abs(g - 81), abs(b - 165)) < 8

        points = [
            (x, y)
            for y in range(roi.height)
            for x in range(roi.width)
            if purple(roi.getpixel((x, y)))
        ]
        require(len(points) > 24, "Could not locate the note badge")
        x = 560 + sum(p[0] for p in points) // len(points)
        y = 140 + sum(p[1] for p in points) // len(points)
        self.run(
            "xdotool",
            "mousemove",
            "--window",
            self.window,
            str(x),
            str(y),
            "click",
            "--repeat",
            "2",
            "--delay",
            "80",
            "1",
        )
        sleep(0.18)

    def editor(self):
        with self.open():
            source, old = self.snapshot("demo", 0)
            require(len(old) == 1, "Need a demo footnote")
            original_id = old[0]["id"]
            self.open_note("sample")
            self.key("Tab", "Escape")
            sleep(0.2)
            require(
                self.snapshot("cancel_tab", 0) == (source, old), "Tab edited parent"
            )
            self.open_note("cancelled")
            self.type_text("xyz")
            self.shot("typing")
            require(
                self.snapshot("typing", 0) == (source, old), "Draft escaped to parent"
            )
            self.key("ctrl+Return")
            committed, notes = self.snapshot("commit", 1)
            old[0]["kind"]["Footnote"]["body"]["source"] += "xyz"
            require(committed == source and notes == old, "Footnote edit lost")
            self.key("ctrl+a", "ctrl+x")
            require(self.snapshot("cut", 2) == ("", []), "Cut left objects behind")
            self.key("ctrl+v")
            pasted, notes = self.snapshot("paste", 3)
            require(len(notes) == 1 and notes[0]["id"] != original_id, "No new note ID")
            old[0]["id"] = notes[0]["id"]
            require(pasted == source and notes == old, "Pasted note content differs")
            sleep(0.3)
            self.open_note("pasted")
            self.key("z", "ctrl+Return")
            old[0]["kind"]["Footnote"]["body"]["source"] += "z"
            require(
                self.snapshot("edit_copy", 4) == (source, old),
                "Copy is no longer editable",
            )
        with self.open():
            require(
                self.snapshot("reopen", 4) == (source, old), "Reopened copy differs"
            )
            self.shot("reopened")

    def table(self):
        self.seed("text")
        with self.open():
            self.key("End", "Return", "slash", "Return")
            sleep(0.2)
            self.shot("open")
            source, initial = self.snapshot("insert", 3)
            require(len(initial) == 1 and "Table" in initial[0]["kind"], "No table")
            self.key("a", "b", "Tab", "c", "d", "Tab")
            sleep(0.2)
            require(
                self.snapshot("draft", 3) == (source, initial),
                "Table escaped to parent",
            )
            self.shot("draft")
            self.key("ctrl+Return")
            text, objects = self.snapshot("confirm", 4)
            row = objects[0]["kind"]["Table"]["rows"][0]
            require(
                [c["text"] for c in row[:2]] == ["ab", "cd"] and text == source,
                "Edited cells did not reach the store",
            )
            self.key("ctrl+z")
            require(
                self.snapshot("undo", 5) == (source, initial),
                "Undo did not restore cells",
            )
            self.key("ctrl+shift+z")
            require(
                self.snapshot("redo", 6) == (source, objects),
                "Redo did not restore cells",
            )
        with self.open():
            require(
                self.snapshot("reopen", 6) == (source, objects),
                "Reopened table differs",
            )

    def find(self):
        initial = ["# Alpha road\nroad (road)", "# Beta\nroad"]
        self.seed(*initial)
        with self.open():
            self.key("ctrl+h")
            self.type_text("road")
            self.key("Return", "Tab")
            self.type_text("path")
            self.shot("replace")
            self.key("ctrl+Return")
            sleep(0.25)
            self.shot("replaced")
            self.expect("replace_all", [initial[0].replace("road", "path"), initial[1]])
            self.key("Escape", "ctrl+z")
            self.expect("undo_replace", initial)
            self.key("ctrl+o")
            self.type_text("road")
            sleep(0.25)
            self.key("Down", "Return")
            self.shot("opened")
            self.key("x")
            self.expect("second_hit", [initial[0], "# Beta\nx"])
        with self.open():
            self.expect("reopened", [initial[0], "# Beta\nx"])

    def stream(self):
        self.seed("first", "second")
        with self.open():
            self.key("ctrl+End")
            sleep(0.4)
            self.shot("first")
            with sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True) as db:
                ids = [
                    r[0]
                    for r in db.execute(
                        "SELECT id FROM sheets ORDER BY manual_order,created_at,rowid"
                    )
                ]
                for i in range(100):
                    keys = ("Right", "Left") if i % 2 == 0 else ("Down", "Up")
                    for key, target in zip(keys, reversed(ids)):
                        self.run("xdotool", "key", "--delay", "16", key)
                        deadline = monotonic() + 4
                        while True:
                            row = db.execute(
                                "SELECT payload_json FROM workspace_state WHERE scope='main'"
                            ).fetchone()
                            if row and json.loads(row[0])["active_sheet_id"] == target:
                                break
                            require(
                                monotonic() < deadline, f"{key} failed in round {i + 1}"
                            )
                            sleep(0.012)
                    if i % 25 == 24:
                        self.record["checks"].append(
                            {"step": "round_trips", "count": i + 1, "ok": True}
                        )
            self.key("x")
            self.expect("one_insert", ["firstx", "second"])
            self.shot("returned")
        with self.open():
            self.expect("reopened", ["firstx", "second"])


if __name__ == "__main__":
    raise SystemExit(main(EditorCase, ("editor", "table", "stream", "find")))
