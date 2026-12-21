#!/usr/bin/env python3
"""Fit the same long-path vault in three tiled windows in both languages."""

from time import sleep

from PIL import ImageChops
from sync_conflicts import ConflictCase
from x11 import main, require

SIZES = [(400, 324), (640, 394), (900, 480)]


class Tiles(ConflictCase):
    def wheel(self, up=False, *, destination=False):
        _, _, width, height = self.geometry()
        self.run(
            "xdotool",
            "mousemove",
            "--window",
            self.window,
            str(width // 2),
            str(height - 80 if destination else height // 2 + 24),
            "click",
            "--repeat",
            "16",
            "--delay",
            "30",
            "4" if up else "5",
        )
        sleep(0.28)

    def capture(self, step):
        image = self.shot(step)
        w, h = image.size

        # In the isolated light profile the modal is white, over a dim scrim.
        # The old 440px minimum reached the right edge of the 400px window.
        def light(x, y):
            return min(image.getpixel((x, y))) >= 235

        require(any(light(w // 2, y) for y in range(h)), f"{step}: no dialog")
        require(
            not any(light(x, y) for x in (1, w - 2) for y in range(h)),
            f"{step}: dialog clipped horizontally",
        )
        require(
            not any(light(x, y) for y in (1, h - 2) for x in range(w)),
            f"{step}: dialog clipped vertically",
        )
        self.record["checks"].append({"step": step + "-bounds", "ok": True})
        return image

    def panels(self, page, scroll=False):
        sleep(0.45)
        for width, height in SIZES:
            self.resize(width, height)
            if scroll:
                self.wheel(True, destination=page == "export")
            start = self.capture(f"{page}-{width}")
            if scroll:
                if page == "prefs" and width == 400:
                    self.key("Page_Down", "Page_Down")
                    sleep(0.3)
                else:
                    self.wheel(destination=page == "export")
                end = self.capture(f"{page}-{width}-end")
                if width == 400 and page in ("prefs", "ssh", "preview", "export"):
                    require(
                        ImageChops.difference(start, end).getbbox() is not None,
                        f"{page}: controls did not scroll",
                    )
        self.resize(1360, 840)
        if scroll:
            self.wheel(True)

    def review(self, step):
        self.panels(step, True)

    def small_confirmation(self, button):
        self.resize(400, 324)
        self.wheel()
        self.capture(button + "-at-400")
        self.click(172 if button == "cancel" else 82, 211)
        self.resize(1360, 840)
        self.wheel(True)

    def cancel_confirmation(self):
        self.small_confirmation("cancel")

    def confirm_merge(self):
        self.small_confirmation("confirm")

    def exercise(self, chinese):
        for i in range(3):
            self.vault /= f"沿海调查记录 Coastal-Field-Notes-long-directory-{i}-archive"
        self.vault.mkdir(parents=True, mode=0o700)
        self.env["WRITER_DATA_DIR"] = str(self.vault)
        self.db = self.vault / "library.sqlite"
        title = "沿海调查 Coastal Notes"
        self.seed(title)
        with self.open():
            if chinese:
                self.key("F10", "Up", "Up", "Up", "Return")
            self.key("ctrl+comma")
            self.panels("prefs", True)
            self.key("ctrl+Tab")
            self.panels("fonts")
            self.key("ctrl+Tab")
            self.panels("markdown")
            self.key("ctrl+Tab")
            sleep(0.45)
            self.click(500, 167)
            self.click(570, 207)
            self.type_text("mini:/srv/" + "long-directory-" * 4 + "last")
            self.panels("ssh", True)
            self.key("Escape", "ctrl+alt+b")
            self.panels("backup")
            self.key("Escape", "ctrl+6")
            self.panels("export", True)
            self.resize(400, 324)
            require(
                not list(self.vault.rglob("*.md")),
                "preview exported without confirmation",
            )
            self.key("Return")
            self.wait(
                "export-confirmed", lambda: len(list(self.vault.rglob("*.md"))) == 1
            )
            require(
                next(self.vault.rglob("*.md")).read_text().strip() == title,
                "wrong export body",
            )
            self.key("Escape", "ctrl+End", "x")
            self.expect("small-window-editor-remains-usable", [title + "x"])

    def english(self):
        self.exercise(False)

    def chinese(self):
        self.exercise(True)


if __name__ == "__main__":
    raise SystemExit(main(Tiles, ("english", "chinese", "mixed")))
