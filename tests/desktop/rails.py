#!/usr/bin/env python3
"""Verify hit targets, hover, one-level collapse and restoration under Xvfb."""

from pathlib import Path
from time import sleep

from PIL import ImageChops
from x11 import Case, digest, main, require

DOCUMENT = """- Geometry
  - Derivation
    - Examples
      - Proof
    - Notes
  - Implementation
    - Test
  - Leaf
- Next"""


class Rails(Case):
    def frame(self, step, x=890, y=420):
        self.run("xdotool", "mousemove", "--window", self.window, str(x), str(y))
        sleep(0.3)
        return self.shot(step)

    def check(self, step, ok, **data):
        self.record["checks"].append({"step": step, "ok": ok, **data})
        require(ok, f"{step}: {data}")

    def matches(self, step, first, second):
        # A caret may blink on the first line. Compare the children only.
        diff = ImageChops.difference(first, second).crop((585, 122, 830, 357))
        self.check(step, not diff.getbbox(), differences=diff.getbbox())

    def unchanged(self, step):
        self.expect(step, [DOCUMENT])
        self.check(step + "_view_only", self.record["checks"][-1]["head_revs"] == [0])

    def rails(self):
        self.record["rails_sha256"] = digest(Path(__file__).read_bytes())
        self.seed(DOCUMENT)

        def width(image, x, y):
            return sum(image.getpixel((i, y))[0] < 245 for i in range(x - 9, x + 10))

        with self.open():
            self.key("ctrl+Home")
            initial = self.frame("initial")
            # Move just inside the rail hitbox, offset from the 1 px stroke.
            hover = self.frame("hover", 607, 193)
            widths = [width(hover, 603, y) for y in range(124, 313)]
            self.check(
                "hover_width",
                min(widths) == max(widths) == 4
                and width(initial, 603, 193) == width(hover, 621, 193) == 1,
                hover_min=min(widths),
                hover_max=max(widths),
            )
            self.click(607, 193)
            reduced = self.frame("reduced")
            markers = [width(reduced, 621, y) for y in (135, 163, 191)]
            self.check(
                "two_branches_one_leaf",
                15 <= min(markers[:2]) <= max(markers[:2]) <= 17
                and 5 <= markers[2] <= 7
                and 5 <= width(reduced, 603, 219) <= 7
                and width(reduced, 621, 247) == 0,
                marker_diameters=markers,
            )
            self.unchanged("reduced")
            self.click(602, 163)
            self.matches("outer_restored", initial, self.frame("restored"))

            # Preserve a nested fold and a separate manually folded sibling.
            self.click(620, 196)
            inner = self.frame("inner")
            self.check("inner_only", 15 <= width(inner, 639, 163) <= 17)
            self.click(621, 219)
            manual = self.frame("manual")
            self.check("manual_sibling", 15 <= width(manual, 621, 219) <= 17)
            self.click(602, 135)
            self.matches("mixed_collapse", reduced, self.frame("mixed"))
            self.click(602, 135)
            self.matches("mixed_restore", manual, self.frame("mixed_restored"))
            self.unchanged("restored")
        with self.open():
            self.key("ctrl+Home")
            self.matches("reopen_unfolded", initial, self.frame("reopened"))
            self.unchanged("reopened")


if __name__ == "__main__":
    raise SystemExit(main(Rails, ("rails",)))
