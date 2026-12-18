#!/usr/bin/env python3
"""R3-29 Keyboard, language and contrast checks on a private X11 desktop."""

import json
from pathlib import Path
from time import sleep

from PIL import ImageChops
from x11 import Case, digest, main, require


class AppearanceCase(Case):
    def check(self, label, ok, **values):
        self.record["checks"].append({"step": label, "ok": bool(ok), **values})
        require(ok, label)

    def prefs(self, label, expected):
        actual = json.loads((self.vault / "preferences.json").read_text())
        self.check(
            label,
            actual == expected,
            chinese=actual["chinese"],
            high_contrast=actual["high_contrast"],
        )

    def capture(self, name, *keys):
        self.key(*keys)
        sleep(0.35)
        return self.shot(name)

    @staticmethod
    def changed(a, b, rect):
        d = ImageChops.difference(a.crop(rect), b.crop(rect)).convert("L")
        return sum(d.histogram()[24:])

    def appearance(self):
        self.record["appearance_sha256"] = digest(Path(__file__).read_bytes())
        body = "# 文字与颜色\nA keyboard-only trial"
        sidebar = (4, 48, 215, 400)
        # Avoid the caret and live word counts when comparing a restart.
        tools = (600, 807, 1270, 839)
        center = (400, 120, 950, 662)
        self.seed(body)
        with self.open():
            defaults = json.loads((self.vault / "preferences.json").read_text())
            english = self.shot("en")
            self.check(
                "title_en",
                self.run("xdotool", "getwindowname", self.window) == "Sanxiu",
            )
            self.capture("menu", "F10", "Up", "Up", "Up")
            # The release binary embeds only GPUI Kit's default icon subset.
            # A missing SVG is logged on each repaint without crashing the UI.
            self.check(
                "menu_assets_loaded",
                b"could not find asset at path"
                not in (self.root / "console.log").read_bytes(),
            )
            chinese = self.capture("zh", "Return")
            self.check(
                "title_zh",
                self.run("xdotool", "getwindowname", self.window) == "散修 Sanxiu",
            )
            self.prefs("chinese", {**defaults, "chinese": True})
            for label, rect in (("sidebar", sidebar), ("markup_tools", tools)):
                n = self.changed(english, chinese, rect)
                self.check("translate_" + label, n > 200, changed_pixels=n)
            contrast = self.capture("contrast", "F10", "Up", "Up", "Return")
            saved = {**defaults, "chinese": True, "high_contrast": True}
            self.prefs("contrast", saved)
            n = self.changed(chinese, contrast, (0, 34, 1360, 800))
            self.check("contrast_pixels", n > 500, changed_pixels=n)
            general = self.capture("general", "ctrl+comma")
            fonts = self.capture("fonts", "ctrl+Tab")
            markdown = self.capture("markdown", "ctrl+Tab")
            returned = self.capture("reverse", "ctrl+shift+Tab")
            for name, a, b in [
                ("show_general", contrast, general),
                ("next_fonts", general, fonts),
                ("next_markdown", fonts, markdown),
                ("back_fonts", markdown, returned),
            ]:
                n = self.changed(a, b, center)
                self.check(name, n > 2000, changed_pixels=n)
            n = self.changed(fonts, returned, center)
            self.check("same_fonts_after_reverse", n < 100, changed_pixels=n)
            self.key("Escape")
            diagnostics = self.capture("diagnostics", "F12")
            n = self.changed(diagnostics, contrast, center)
            self.check("show_diagnostics", n > 500, changed_pixels=n)
            restored = self.capture("escaped", "Escape")
            n = self.changed(restored, contrast, sidebar)
            self.check("restore_sidebar", n == 0, changed_pixels=n)
            self.expect("no_accidental_edit", [body])
            self.key("ctrl+End", "x")
            self.expect("editor_after_escape", [body + "x"])
            sleep(0.2)
        with self.open():
            self.prefs("restart_preferences", saved)
            restarted = self.shot("restart")
            for name, rect in (("restart_sidebar", sidebar), ("restart_markup", tools)):
                n = self.changed(contrast, restarted, rect)
                self.check(name, n == 0, changed_pixels=n)
            self.expect("restart_text", [body + "x"])
            self.key("F10", "Up", "Up", "Return")
            sleep(0.3)
            self.prefs("disable_contrast", {**saved, "high_contrast": False})
            back = self.capture("english", "F10", "Up", "Up", "Up", "Return")
            self.prefs(
                "disable_chinese", {**saved, "high_contrast": False, "chinese": False}
            )
            n = self.changed(english, back, sidebar)
            self.check("english_restored", n == 0, changed_pixels=n)
            self.expect("edits_preserved", [body + "x"])


if __name__ == "__main__":
    raise SystemExit(main(AppearanceCase, ("appearance",)))
