#!/usr/bin/env python3
"""Study topics, read-only Agent output and v1 upgrade on a private X11 display."""

import json
import sqlite3
from contextlib import closing
from time import sleep

from PIL import ImageChops
from x11 import Case, main, require

LESSON = """# 留白如何引导视线
## 从一个问题开始
打开阅读器，先看到书名，还是先看到一排按钮？我把两个版本并排放好，试着说出第一眼落在哪里。

## 做一次对照
第一版给所有按钮加上描边。第二版只保留「继续阅读」的底色，把导出和设置收进菜单。书名下方多留一行空白。

- 书名和作者靠近，表示它们属于同一组。
- 章节之间留出更大间距，提示内容已经切换。
- 次要操作留在需要时能找到的位置。

## 换个场景
如果这是一个电路仿真工具，哪一个操作应该最先被看见？我会把运行按钮放在波形图旁边，再请同学试一次。"""

PROBE = (
    LESSON
    + """

## 验证记录
::对照:: 与 $a+b$，中文 ABC 混排。++私下备注++ ||删去的草稿||

```rust
let width = 16;
```"""
)


class LearningCase(Case):
    def preferences(self, theme):
        (self.vault / "preferences.json").write_text(
            json.dumps(
                {
                    "chinese": True,
                    "default_export_format": "pdf",
                    "theme": theme,
                    "continuous_mode": False,
                }
            )
        )

    def workspace(self):
        self.preferences("light")
        with self.open():
            self.shot("sample")
            self.click(217, 180)
            self.shot("topic")
            self.key("Return")
            sleep(0.4)
            self.shot("created")
            self.type_text("Gestalt")
            self.key("ctrl+s")
            sleep(0.3)
        with closing(sqlite3.connect(self.db)) as db, db:
            groups = db.execute("""
                SELECT id, name FROM nodes WHERE kind LIKE 'study_%'
                ORDER BY manual_order
            """).fetchall()
            require(
                [g[1] for g in groups] == ["资料", "笔记", "练习"], f"Groups {groups}"
            )
            self.record["checks"].append({"step": "topic_groups", "ok": True})
            db.execute("UPDATE nodes SET name='产品设计' WHERE kind='project'")
        group = groups[1][0]
        for text in (
            "# 色彩与阅读节奏\n比较同一页文字在不同背景下的易读性。",
            "# 交互反馈的时机\n按下按钮后，用户需要知道什么？",
            LESSON,
        ):
            note_id = self.run(self.binary, "new-sheet", "--group", group, stdin=text)
        # Simulate the tags of an existing topic on a closed vault.
        with closing(sqlite3.connect(self.db)) as db, db:
            for tag in ["排版", "视觉层级"]:
                db.execute(
                    """
                   INSERT INTO keywords (id, scope_id, name, match_key)
                   SELECT ?, parent_id, ?, ? FROM nodes WHERE id=?
                """,
                    (tag, tag, tag, group),
                )
                db.execute("INSERT INTO sheet_keywords VALUES (?, ?)", (note_id, tag))
        doc = json.loads(self.run(self.binary, "read-note", note_id, "--json"))
        require(doc["tags"] == ["排版", "视觉层级"], "Missing tags")
        for theme in ("light", "dark"):
            self.preferences(theme)
            with self.open():
                self.shot(theme + "-open")
                self.click(350, 110)
                self.key("ctrl+4")
                self.run("xdotool", "mousemove", "1500", "950")
                sleep(0.4)
                frame = self.shot(theme)
                if theme == "light":
                    self.key("ctrl+6")
                    sleep(0.6)
                    self.shot("export")
                    self.key("Escape")
                self.key("ctrl+period")
                sleep(0.4)
                bare = self.shot(theme + "-immersive")
                self.key("Escape")
                sleep(0.4)
                restored = self.shot(theme + "-restored")
                toolbar = (0, 0, 1360, 46)
                require(
                    ImageChops.difference(frame, bare).crop(toolbar).getbbox(),
                    "Did not enter immersive mode",
                )
                require(
                    not ImageChops.difference(frame, restored).crop(toolbar).getbbox(),
                    "Escape did not restore the toolbar",
                )
                self.record["checks"].append(
                    {"step": theme + "_escape_from_list", "ok": True}
                )
                self.key("ctrl+4")

    def migration(self):
        note_id = self.run(self.binary, "new-sheet", stdin=PROBE)
        self.preferences("light")

        def render(label):
            with self.open():
                self.key("ctrl+Home", "ctrl+Return")
                self.run("xdotool", "mousemove", "1500", "950")
                sleep(0.5)
                self.expect(label, [PROBE])
                result = json.loads(
                    self.run(self.binary, "read-note", note_id, "--json")
                )
                body = result["markdown"]
                require(
                    result["id"] == note_id and result["kind"] == "note",
                    "Wrong document",
                )
                require(
                    result["format_version"] == 2 and "中文 ABC 混排" in body,
                    "Wrong text",
                )
                for marker in ("私下备注", "删去的草稿", "\U0010fffd"):
                    require(marker not in body, f"Agent received {marker!r}")
                # Focus is in the list, away from the editor. Compare the
                # whole visible column without chrome or transient notices.
                column = self.shot(label).crop((512, 84, 1330, 784))
                require(
                    column.convert("L").getextrema()[0] < 100
                    and column.convert("L").getextrema()[1] > 220,
                    "Blank render",
                )
                return column, result

        before, original = render("baseline")
        # Reproduce the pre-document schema on this disposable, closed vault.
        with closing(sqlite3.connect(self.db)) as db:
            db.executescript("""
                DROP TRIGGER remove_trashed_note_document;
                DROP TABLE note_documents;
                UPDATE schema_meta SET value='1' WHERE key='schema_version';
            """)
        after, migrated = render("upgraded")
        require(original == migrated, "Agent document changed across upgrade")
        backups = list((self.vault / "backups").glob("bk-*/manifest.json"))
        require(len(backups) == 1, f"Expected one backup, found {len(backups)}")
        diff = ImageChops.difference(before, after)
        require(not diff.getbbox(), f"Rendered text changed at {diff.getbbox()}")
        self.record["checks"].append(
            {"step": "identical_editor_and_document", "ok": True}
        )


if __name__ == "__main__":
    raise SystemExit(main(LearningCase, ("workspace", "migration")))
