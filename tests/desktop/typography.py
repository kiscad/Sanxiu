#!/usr/bin/env python3
"""Measure line advances on a real X11 window. Uses x11.py's private desktop."""

import json
from itertools import pairwise
from pathlib import Path
from statistics import median
from time import sleep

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


if __name__ == "__main__":
    raise SystemExit(main(Layout, ("lines",)))
