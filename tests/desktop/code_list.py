#!/usr/bin/env python3
"""Compare standalone and outline code blocks in a private X11 desktop."""

import json
from pathlib import Path
from time import sleep

from PIL import ImageChops
from x11 import Case, digest, main, require


class CodeList(Case):
    def frame(self, label):
        sleep(0.4)
        return self.shot(label)

    @staticmethod
    def card_bounds(frame):
        # Sample the blank middle of the code card, away from its text,
        # caret, language chip and gutters. Look for a tinted background
        # without depending on an exact RGB triplet.
        ys = []
        for y in range(100, 300):
            r, g, b = frame.getpixel((1040, y))[:3]
            if r > 220 and b < r - 8 and b < g:
                ys.append(y)
        return (ys[0], ys[-1]) if ys else None

    def density(self):
        """Check matching backgrounds, gutters, syntax colors and language labels."""
        self.record["code_list_sha256"] = digest(Path(__file__).read_bytes())
        lines = [
            "fn square(n: i32) -> i32 {",
            "    let result = n * n;",
            "    result",
            "}",
        ]
        code = "\n".join(["```rust", *lines, "```"])
        nested = "  - " + code.replace("\n", "\n    ")
        source = f"# Code samples\n{code}\n- Implementation\n{nested}\nAfter"
        self.seed(source)
        for theme in ("light", "dark"):
            # A generous prose setting should not change the code rhythm.
            prefs = {"theme": theme, "line_height": 1.8}
            (self.vault / "preferences.json").write_text(json.dumps(prefs))
            with self.open():
                self.key("ctrl+Home")
                frame = self.frame(theme)
                background = frame.getpixel((1050, 490))
                # Sample an empty column between the code and language.
                runs = []
                for y in range(114, 500):
                    if frame.getpixel((1050, y)) == background:
                        continue
                    if not runs or y > runs[-1][-1] + 1:
                        runs.append([])
                    runs[-1].append(y)
                runs = [r for r in runs if len(r) > 40]
                heights = [len(r) for r in runs]
                require(
                    heights == [86, 86],
                    f"Expected 4 x 20 px plus padding, got {heights}",
                )

                def parts(frame, run):
                    top = run[0]
                    color = frame.getpixel((1050, top))
                    left = next(
                        x
                        for x in range(580, 760)
                        if frame.getpixel((x, top + 4)) == color
                    )
                    area = frame.crop((left, top, left + 345, top + len(run)))
                    language = frame.crop((1200, top, 1275, top + len(run)))
                    require(len(area.getcolors(65536)) > 40, "Missing highlighted code")
                    require(
                        len(language.getcolors(65536)) > 10, "Missing language chip"
                    )
                    return area, language

                first = parts(frame, runs[0])
                second = parts(frame, runs[1])
                for a, b in zip(first, second, strict=True):
                    diff = ImageChops.difference(a, b).getbbox()
                    require(not diff, f"Inconsistent code style, changed area {diff}")
                self.record["checks"].append(
                    {
                        "step": theme + "_identical_cards",
                        "heights": heights,
                        "ok": True,
                    }
                )
                if theme == "light":
                    top = runs[0][0]
                    self.click(1242, top + 13)
                    self.key("x")
                    self.expect(
                        "standalone_language", [source.replace("rust", "rustx", 1)]
                    )
                    self.key("ctrl+z", "ctrl+Home")
                    sleep(0.3)
                    self.click(690, top + 53)
                    self.key("End", "x")
                    self.expect(
                        "standalone_body",
                        [source.replace("result\n}", "resultx\n}", 1)],
                    )
                    self.frame("standalone-edit")
                    self.key("ctrl+z")
                self.expect(theme + "_original", [source])

    def listing(self):
        self.record["code_list_sha256"] = digest(Path(__file__).read_bytes())
        before = "- Geometry\n  - Implementation\n    - "
        self.seed(before)
        with self.open():
            self.key("ctrl+End", "slash", "Down", "Down", "Return")
            fence = before + "```rust\n      \n      ```"
            self.expect("slash", [fence])
            self.frame("empty")
            self.type_text("let n = 2;")
            self.key("Return", "Tab")
            self.type_text("n * n")
            full = fence.replace("\n      \n", "\n      let n = 2;\n        n * n\n")
            self.expect("newlines", [full])
            editing = self.card_bounds(self.frame("indented"))
            self.key("shift+Tab")
            full = full.replace("        n * n", "      n * n")
            self.expect("outdent", [full])
            self.key("ctrl+End", "Return")
            self.type_text("Check")
            full += "\n    - Check"
            self.expect("sibling", [full])
            preview = self.card_bounds(self.frame("preview"))
            require(
                preview and editing and editing[1] - preview[1] >= 30,
                "Code fences did not collapse after leaving the listing",
            )
            # The language chip targets the info string. Clicking a preview
            # body line puts the editing cursor on that same source line.
            self.click(1242, preview[0] + 13)
            self.key("x")
            self.expect("language", [full.replace("rust", "rustx")])
            self.key("ctrl+z", "ctrl+End")
            sleep(0.25)
            self.click(764, preview[1] - 13)
            self.key("End", "x")
            self.expect("body", [full.replace("n * n", "n * nx")])
            self.key("ctrl+z")
            self.expect("undo_body", [full])
            self.key("ctrl+Home", "ctrl+Up")
            require(
                self.card_bounds(self.frame("folded")) is None,
                "Folded outline still displays its code listing",
            )
            self.expect("fold", [full])
            self.key("ctrl+Down")
            require(
                self.card_bounds(self.frame("restored")) == preview,
                "Expansion did not restore the compact listing",
            )
            self.record["checks"].append(
                {
                    "step": "compact_and_fold",
                    "editing_height": editing[1] - editing[0] + 1,
                    "preview_height": preview[1] - preview[0] + 1,
                    "ok": True,
                }
            )
        with self.open():
            self.expect("reopened", [full])
            require(
                self.card_bounds(self.frame("reopen")) == preview,
                "Reopened listing does not match the compact preview",
            )


if __name__ == "__main__":
    raise SystemExit(main(CodeList, ("listing", "density")))
