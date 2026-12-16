#!/usr/bin/env python3
"""Editor scroll range, drag and presentation in a disposable X11 profile."""

import json
from time import sleep

from PIL import ImageChops
from x11 import Case, main, require


class ScrollbarCase(Case):
    def move(self, x, y):
        self.run("xdotool", "mousemove", "--window", self.window, str(x), str(y))
        sleep(0.2)

    def thumb(self, label, *, hidden=False, bare=False):
        sleep(0.2)
        image = self.shot(label).convert("L")
        # Compare the track to the empty margin alongside it. This also
        # detects an invisible dark-on-dark thumb in the night theme.
        top, bottom = (0, 834) if bare else (46, 804)
        edge = image.crop((1346, top, 1360, bottom))
        margin = image.crop((1320, top, 1334, bottom))
        box = ImageChops.difference(edge, margin).point(lambda p: p > 24).getbbox()
        data = self.record["screenshots"][-1]
        data["thumb"] = box
        if hidden:
            require(not box, f"{label}: unexpected thumb {box}")
            return
        require(box, f"{label}: no thumb")
        x, y, right, end = box
        require(4 <= right - x <= 9 and end - y >= 24, f"{label}: invalid {box}")
        return y + top, end + top

    def light(self):
        self.exercise("light")

    def dark(self):
        self.exercise("dark")

    def exercise(self, theme):
        short = "# 笔记\n两行文字"
        full = "# 读书摘要\n" + "\n".join(f"Paragraph {i}" for i in range(19))
        long = "# 课程记录\n" + "\n".join(f"Paragraph {i}" for i in range(120))
        self.seed(short, full, long)
        (self.vault / "preferences.json").write_text(
            json.dumps({"theme": theme, "chinese": True, "continuous_mode": False})
        )
        with self.open():
            self.move(1353, 110)
            self.thumb("short", hidden=True)
            self.click(350, 178)
            self.click(950, 520, button=5)
            self.move(1353, 110)
            self.thumb("fits", hidden=True)
            self.click(350, 255)
            self.click(625, 148)
            top = self.thumb("long")
            require(top[0] < 55 and top[1] < 240, f"Wrong initial range {top}")
            self.click(1353, 410)
            middle = self.thumb("jump")
            require(abs(sum(middle) / 2 - 410) <= 3, f"Bad jump {middle}")
            self.click(930, 380, button=5)
            wheel = self.thumb("wheel")
            require(wheel[0] > middle[0], "Wheel did not move thumb")
            self.move(1353, sum(wheel) // 2)
            self.run("xdotool", "mousedown", "1")
            self.move(1353, 625)
            drag = self.thumb("drag")
            require(abs(sum(drag) / 2 - 625) <= 3, f"Drag lost grab point {drag}")
            # The drag must stay captured even outside the track.
            self.move(1090, 800)
            self.run("xdotool", "mouseup", "1")
            end = self.thumb("bottom")
            require(796 <= end[1] <= 802, f"Bottom not reached {end}")
            self.key("ctrl+Home")
            require(self.thumb("home") == top, "Home did not restore the top")
            self.key("ctrl+End")
            require(self.thumb("end") == end, "End did not reach the bottom")
            self.click(1353, 350)
            self.key("ctrl+End")
            self.move(1090, 320)
            require(self.thumb("end-again") == end, "End ignored an offscreen caret")
            self.key("ctrl+period")
            sleep(2.8)
            self.thumb("immersive-idle", hidden=True, bare=True)
            self.move(1353, 750)
            require(self.thumb("immersive-hover", bare=True)[1] >= 826, "Lost end")
            self.click(1353, 70)
            require(self.thumb("immersive-jump", bare=True)[0] < 10, "Cannot jump")
            self.key("Escape")
            self.move(1090, 320)
            require(self.thumb("restored") == top, "Wrong track after Escape")
            self.click(350, 110)
            self.move(1353, 300)
            self.thumb("switch", hidden=True)
            self.expect("unchanged", [short, full, long])


if __name__ == "__main__":
    raise SystemExit(main(ScrollbarCase, ("light", "dark")))
