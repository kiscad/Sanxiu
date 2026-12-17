#!/usr/bin/env python3
"""Measure line advances and mixed-script fonts on x11.py's private desktop."""

import json
import sqlite3
from contextlib import closing
from itertools import pairwise
from pathlib import Path
from statistics import median
from time import sleep

from PIL import ImageChops
from x11 import Case, digest, main, require


def baselines(frame):
    # Exclude lists, chrome, caret and toolbars. The fixture fills the sampled
    # column with CJK glyphs, without blank paragraphs.
    column = frame.crop((628, 73, 1210, 765)).convert("L")
    ink = [
        y
        for y in range(column.height)
        if sum(column.crop((0, y, column.width, y + 1)).histogram()[:155]) > 20
    ]
    runs = []
    for y in ink:
        if not runs or y - runs[-1][-1] > 2:
            runs.append([])
        runs[-1].append(y)
    return [73 + r[0] for r in runs if len(r) > 7]


class Layout(Case):
    def lines(self):
        self.record["typography_sha256"] = digest(Path(__file__).read_bytes())
        text = "星光隐去，江面宽阔，只有两艘渡船在远处慢慢行驶。" * 36
        self.seed(text)
        observed = []
        path = self.vault / "preferences.json"
        for factor in (1.4, 1.6, 1.8):
            path.write_text(json.dumps({"font_size_px": 16.5, "line_height": factor}))
            with self.open():
                self.key("ctrl+Home")
                sleep(0.3)
                frame = self.shot(str(factor))
                rows = baselines(frame)
                require(len(rows) >= 11, f"Expected at least 11 lines, found {rows}")
                advance = (rows[10] - rows[0]) / 10
                observed.append(advance)
                step = median(b - a for a, b in pairwise(rows))
                ok = max(abs(step - 16.5 * factor), abs(advance - 16.5 * factor)) <= 1
                self.record["checks"].append(
                    {
                        "step": f"spacing_{factor}",
                        "ok": ok,
                        "first_11_line_tops": rows[:11],
                        "mean_advance_px": advance,
                        "median_advance_px": step,
                    }
                )
                require(ok, f"Wrong line advance for {factor}, got {advance} / {step}")
                self.expect("unchanged", [text])
        require(
            observed[0] < observed[1] < observed[2], "Spacing setting had no effect"
        )

    def fonts(self):
        self.record["typography_sha256"] = digest(Path(__file__).read_bytes())
        sans, serif, latin = "Noto Sans CJK SC", "Noto Serif CJK SC", "DejaVu Serif"
        installed = self.run("fc-list", "--format", "%{family}\\n").splitlines()
        names = {name for aliases in installed for name in aliases.split(",")}
        missing = {sans, serif, latin} - names
        require(not missing, f"Install test font families: {sorted(missing)}")

        # Use the same sample in prose and a single wide table column. Bind
        # the table to its marker in this disposable vault before first open.
        sample = "字体与排版    Designing Text 123"
        source = f"Sanxiu\n{sample}\n(tbl)"
        self.seed(source)
        rows = [
            [{"text": s, "is_placeholder": False}] for s in ("章节 Chapter", sample)
        ]
        obj = {
            "id": "typography",
            "start": len(source.encode()) - len("(tbl)"),
            "end": len(source.encode()),
            "kind": {"Table": {"caption": "", "rows": rows}},
        }
        data = json.dumps([obj], ensure_ascii=False, separators=(",", ":"))
        checksum = digest(source.encode() + b"\0" + data.encode())
        with closing(sqlite3.connect(self.db)) as db, db:
            result = db.execute(
                "UPDATE checkpoints SET objects_json=?,checksum=? WHERE source=?",
                (data, checksum, source),
            )
            require(result.rowcount == 1, "Missing table fixture")

        def capture(label, cjk, english):
            prefs = {
                "font_size_px": 20.0,
                "line_height": 1.5,
                "font_cjk": cjk,
                "font_latin": english,
            }
            (self.vault / "preferences.json").write_text(json.dumps(prefs))
            with self.open():
                self.key("ctrl+Home")
                self.run("xdotool", "mousemove", "--window", self.window, "160", "320")
                sleep(0.3)
                page = self.shot(label)
                self.click(700, 260)
                draft = self.shot(label + "-draft")
                self.key("Escape")
                self.expect(label + "_unchanged", [source])
            # Split in the spaces after the five full-width ideographs.
            # Exclude the blinking caret after the last word in the draft.
            return {
                "prose": (
                    page.crop((588, 126, 702, 161)),
                    page.crop((702, 126, 1000, 161)),
                ),
                "table": (
                    page.crop((598, 237, 700, 274)),
                    page.crop((700, 237, 1000, 274)),
                ),
                "draft": (
                    draft.crop((317, 171, 398, 198)),
                    draft.crop((398, 171, 490, 198)),
                ),
            }

        default = "System Default"
        first = capture("sans", sans, default)
        second = capture("serif", serif, default)
        third = capture("latin", serif, latin)
        for name, before, after, changed in (
            ("change_cjk", first, second, 0),
            ("change_latin", second, third, 1),
        ):
            for region, original in before.items():
                diff = [
                    sum(ImageChops.difference(a, b).convert("L").histogram()[24:])
                    for a, b in zip(original, after[region])
                ]
                ok = diff[changed] > 80 and diff[1 - changed] == 0
                step = f"{name}_{region}"
                self.record["checks"].append(
                    {
                        "step": step,
                        "ok": ok,
                        "cjk_pixels": diff[0],
                        "latin_pixels": diff[1],
                    }
                )
                require(ok, f"{step} changed pixels (CJK, Latin): {diff}")

        # Change the font through the picker and compare against the cold
        # start. Escape must reach Preferences after the search field closes.
        with self.open():
            self.key("ctrl+Home", "ctrl+comma", "ctrl+Tab")
            self.click(945, 255)
            self.click(474, 344)  # System Default
            self.key("Escape")
            sleep(0.35)
            live = self.shot("reset-latin")
            prefs = json.loads((self.vault / "preferences.json").read_text())
            require(
                prefs["font_cjk"] == serif and prefs["font_latin"] == default,
                "Resetting Latin in the picker did not preserve CJK",
            )
            diff = ImageChops.difference(
                live.crop((702, 126, 1000, 161)), second["prose"][1]
            )
            require(diff.getbbox() is None, "Live Latin reset differs from cold start")
            self.expect("picker_unchanged", [source])


if __name__ == "__main__":
    raise SystemExit(main(Layout, ("lines", "fonts")))
