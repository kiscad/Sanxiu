#!/usr/bin/env python3
"""Verify real Fcitx5 XIM input in Writer within x11.py's private Xvfb and D-Bus."""

import json
import sqlite3
from contextlib import contextmanager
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
    def before_focus(self, writer, log_start):
        # A visible window does not imply a ready XIM connection. Forcing
        # FocusOut/FocusIn before OpenReply can trigger ResetIc(0, 0) followed
        # by CreateIc(0). Wait for this launch's real CreateIcReply, including
        # on restart where the previous process left replies in the same log.
        deadline = monotonic() + 8
        with (self.root / "console.log").open("rb") as log:
            log.seek(log_start)
            trace = bytearray()
            while True:
                trace.extend(log.read())
                require(b"XIMClientError" not in trace, "XIMClientError before focus")
                if b"<-: CreateIcReply" in trace:
                    break
                require(writer.poll() is None, "Writer exited before XIM was ready")
                require(monotonic() < deadline, "No XIM CreateIcReply before focus")
                sleep(0.02)
        self.record["checks"].append(
            {
                "step": "xim_context_ready",
                "launch": len(self.record["exit_codes"]) + 1,
                "ok": True,
            }
        )

    def input_window(self):
        try:
            return self.run(
                "xdotool", "search", "--onlyvisible", "--name", "^Fcitx5 Input Window$"
            )
        except CalledProcessError as e:
            if e.returncode == 1:
                return ""
            raise

    def candidates(self, label):
        # Fcitx can map a small status window first while loading dictionaries.
        deadline = monotonic() + 8
        while monotonic() < deadline:
            popup = self.input_window()
            if popup.isdecimal():
                data = self.run("xdotool", "getwindowgeometry", "--shell", popup)
                geometry = dict(line.split("=", 1) for line in data.splitlines())
                if int(geometry["WIDTH"]) > 160 and int(geometry["HEIGHT"]) >= 24:
                    return geometry
            sleep(0.06)
        raise AssertionError(f"{label} expected one full Fcitx5 candidate window")

    def popup(self, label, image):
        """Measure candidate origin and the teal insertion bar separately."""
        geometry = self.candidates(label)
        ox, oy, _, _ = self.geometry()
        left, top = int(geometry["X"]) - ox, int(geometry["Y"]) - oy
        width, height = int(geometry["WIDTH"]), int(geometry["HEIGHT"])
        # The table now spans the entire window, so its first cell can
        # appear to the left of the writing column. Ignore the sidebar
        # for the article and footnote cases.
        start_x = 150 if label == "table-preedit" else 530
        pixels = image.load()
        points = [
            (x, y)
            for x in range(start_x, 1190)
            for y in range(86, 205)
            if pixels[x, y][:3] == pixels[x + 1, y][:3] == (20, 94, 85)
            and pixels[x, y + 10][:3] == pixels[x + 1, y + 10][:3] == (20, 94, 85)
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
        if label.endswith("preedit") or label == "pre-cancel":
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

    @contextmanager
    def input_method(self):
        # Trace only in the disposable profile. Never publish keystroke logs.
        self.env.update(XMODIFIERS="@im=fcitx", RUST_LOG="info,zed_xim::client=trace")
        config = Path(self.env["XDG_CONFIG_HOME"]) / "fcitx5"
        config.mkdir()
        (config / "profile").write_text(PROFILE)
        self.record.update(
            driver_sha256=digest(Path(__file__).read_bytes()),
            input="XIM @im=fcitx",
            profile_sha256=digest(PROFILE.encode()),
        )
        # This Xvfb belongs to the suite and uses -noreset. The previous
        # case's fcitx5 process has exited, but its XIM_SERVERS property can
        # remain on the root window. Wait for a fresh registration instead.
        if "@server=fcitx" in self.run("xprop", "-root", "XIM_SERVERS"):
            self.run("xprop", "-root", "-remove", "XIM_SERVERS")
        with process(["fcitx5", "--disable=cloudpinyin"], self.env, self.root) as ime:
            deadline = monotonic() + 8
            while "@server=fcitx" not in self.run("xprop", "-root", "XIM_SERVERS"):
                require(ime.poll() is None and monotonic() < deadline, "No XIM server")
                sleep(0.1)
            self.record["checks"].append({"step": "xim_server", "ok": True})
            yield ime
            require(ime.poll() is None, "Fcitx5 exited during the test")
            require(
                "XIMClientError"
                not in (self.root / "console.log").read_text(errors="replace"),
                "XIMClientError during the Writer/Fcitx5 session",
            )

    def footnote_cut(self):
        """Cut during preedit must leave the selected text and IME range valid."""
        with self.input_method():
            self.seed("abc")
            with self.open():
                self.key("End", "Return", "slash", *["Down"] * 4, "Return")
                text = "abc\n(fn)"
                self.snapshot("footnote", 3, text, "")
                self.pinyin(True)
                self.type_text("zhongwen")
                self.candidates("original")
                self.key("space")
                self.pinyin(False)
                self.key("ctrl+a")
                self.pinyin(True)
                self.type_text("nihao")
                self.candidates("replacement")
                self.key("ctrl+x")
                self.snapshot("after-cut", 3, text, "")
                self.key("space")
                self.pinyin(False)
                self.key("ctrl+Return")
                self.snapshot("saved", 4, text, "你好")
            with self.open():
                self.snapshot("reopen", 4, text, "你好")

    def xim(self):
        with self.input_method() as ime:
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
                self.key("Return", "slash", *["Down"] * 4, "Return")
                text += "\n(fn)"
                self.snapshot("note", 4, text, "")
                self.pinyin(True)
                self.type_text("nihao")
                self.snapshot("note-preedit", 4, text, "")
                self.key("space")
                self.snapshot("note-draft", 4, text, "")
                self.pinyin(False)
                self.key("ctrl+Return")
                self.snapshot("note-saved", 5, text, "你好")
                self.key("Return", "slash", "Return")
                text += "\n(tbl)"
                self.snapshot("table", 8, text, "你好", ["示例1-1", "示例1-2"])
                self.pinyin(True)
                self.type_text("zhongwen")
                self.snapshot("table-preedit", 8, text, "你好", ["示例1-1", "示例1-2"])
                self.key("space")
                self.snapshot("table-draft", 8, text, "你好", ["示例1-1", "示例1-2"])
                self.pinyin(False)
                self.key("Tab", "x", "ctrl+Return")
                self.snapshot("table-saved", 9, text, "你好", ["中文", "x"])
            with self.open():
                self.snapshot("reopened", 9, text, "你好", ["中文", "x"])
                require(ime.poll() is None, "Fcitx5 exited before restart")
                self.key("End")
                self.pinyin(True)
                self.pinyin(False)
        self.check_positions(4)

    def check_positions(self, expected):
        positions = self.record["candidate_positions"]
        near = sum(p["near_caret"] for p in positions)
        self.record["near_caret_count"] = near
        print(f"XIM candidate windows near the caret: {near}/{len(positions)}")
        require(
            near == len(positions) == expected,
            "XIM candidate position did not follow the insertion bar",
        )

    def equations(self):
        """Candidate follows the typeset width, edits remain in XL coordinates."""
        initial = r"- 设 $x_i=\frac{a_i}{b_i}$，$b=4$"
        with self.input_method():
            self.seed(initial)
            with self.open():
                self.key("ctrl+End")
                self.pinyin(True)
                self.snapshot("before", 0, initial)
                self.type_text("nihao")
                self.snapshot("preedit", 0, initial)
                self.key("space")
                self.snapshot("committed", 1, initial + "你好")
                self.type_text("zhong")
                self.snapshot("second-preedit", 1, initial + "你好")
                self.key("Escape")
                self.snapshot("cancel", 1, initial + "你好")
                self.pinyin(False)
                self.key("ctrl+z")
                self.snapshot("undo", 2, initial)
        self.check_positions(2)
        x1, x2 = (p["caret_bottom"][0] for p in self.record["candidate_positions"])
        require(23 < x2 - x1 < 52, "Caret did not advance by two CJK characters")

    def outline(self):
        """A nested list's first editable byte follows its hidden prefix."""
        initial = "- 学习🙂\n  - Plan\n    - [ ] 步骤\n      - 细节\n  - Review"
        edited = initial.replace("Plan", "你好Plan")
        committed = edited.replace("步骤", "中文步骤")
        with self.input_method():
            self.seed(initial)
            with self.open():
                self.key("ctrl+Home", "Down", "Home")
                self.pinyin(True)
                self.snapshot("child-before", 0, initial)
                self.type_text("nihao")
                self.snapshot("child-preedit", 0, initial)
                self.key("space")
                self.snapshot("child-commit", 1, edited)
                self.pinyin(False)

                # Home must skip four spaces, the bullet, and the task marker.
                self.key("Down", "Home")
                self.pinyin(True)
                self.snapshot("task-before", 1, edited)
                self.type_text("zhongwen")
                self.snapshot("task-preedit", 1, edited)
                self.key("space")
                self.snapshot("task-commit", 2, committed)
                self.type_text("nihao")
                self.snapshot("task-cancel-preedit", 2, committed)
                self.key("Escape")
                self.snapshot("task-cancelled", 2, committed)
                self.pinyin(False)

                self.key("ctrl+z")
                self.snapshot("undo", 3, edited)
                self.key("ctrl+shift+z")
                self.snapshot("redo", 4, committed)
            with self.open():
                self.snapshot("reopened", 4, committed)
        self.check_positions(3)
        child, task, after = (
            p["caret_bottom"] for p in self.record["candidate_positions"]
        )
        require(
            task[0] > child[0] + 30
            and task[1] > child[1]
            and after[0] > task[0]
            and after[1] == task[1],
            "Expected a deeper task row and a caret advance after the committed characters",
        )


if __name__ == "__main__":
    raise SystemExit(main(XimCase, ("xim", "footnote_cut", "outline", "equations")))
