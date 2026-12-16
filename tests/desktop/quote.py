#!/usr/bin/env python3
"""Exercise the quote picker, continuation and undo in x11.py's isolated Xvfb."""

from pathlib import Path
from time import sleep

from x11 import Case, digest, main, require


class Quotes(Case):
    def check_rail(self, frame, step):
        # A single grey rule must connect both paragraphs but end before prose.
        pixels = frame.convert("L").load()
        longest = 0
        for x in range(530, 700):
            run = 0
            for y in range(110, 330):
                if (
                    165 <= pixels[x, y] < 245
                    and pixels[x, y] == pixels[x + 1, y]
                    and min(pixels[x - 1, y], pixels[x + 2, y]) > 250
                ):
                    run += 1
                    longest = max(longest, run)
                else:
                    run = 0
        ok = 50 <= longest <= 75  # two 26 px lines plus the paragraph gap
        self.record["checks"].append(
            {"step": step, "continuous_rail_px": longest, "ok": ok}
        )
        require(ok, f"Expected a continuous two-paragraph quote, got {longest}px")

    def quote(self):
        self.record["quote_sha256"] = digest(Path(__file__).read_bytes())
        title = "# 写作札记"
        first = title + "\n> Falling rain."
        both = first + "\n> Distant lights."
        final = both + "\nAfterwards."
        self.seed(title)
        with self.open():
            self.key("ctrl+End", "Return", "slash", *["Down"] * 7, "Return")
            self.expect("slash", [title + "\n> "])
            self.type_text("Falling rain.")
            self.key("Return")
            self.expect("first_return", [first + "\n> "])
            self.type_text("Distant lights.")
            self.expect("continued", [both])
            self.shot("both")
            self.key("Return", "Return")
            self.expect("exit", [both + "\n"])
            self.key("ctrl+z")
            self.expect("undo_exit", [both + "\n> "])
            self.key("ctrl+shift+z")
            self.type_text("Afterwards.")
            self.expect("prose", [final])
            sleep(0.25)
            self.check_rail(self.shot("outside"), "one_rail")
        with self.open():
            self.expect("reopened", [final])
            self.check_rail(self.shot("reopened"), "restored_rail")
            self.key("Up", "End", "x")
            self.expect("previous_paragraph", [both + "x\nAfterwards."])
            self.key("ctrl+z")
            self.expect("undo_input", [final])


if __name__ == "__main__":
    raise SystemExit(main(Quotes, ("quote",)))
