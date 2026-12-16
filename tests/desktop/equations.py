#!/usr/bin/env python3
"""Exercise math glyphs, styles, outline and actual source edits in Xvfb."""

import json
from pathlib import Path
from time import sleep

from x11 import Case, digest, main, require

DOCUMENT = r"""# 数学札记
从 **勾股定理** 到 _几何证明_，设 $a^2+b^2=c^2$，并记 $\sigma^\theta$ 为参数。
## 指数与分数
$$\sigma^\theta$$
令 $x_i=\frac{a_i}{b_i}$，因此 $$\sqrt{a^2+b^2}$$ 可作为 _距离_。
$$\frac{1}{n}\sum_{i=1}^{n}\left(x_i-\bar{x}\right)^2$$
### 推导过程
- 直角三角形
  - 边长关系
    - $$a^2 + b^2 = c^2$$
    - 代入 $a=3$、$b=4$，得到 **答案** $c=5$。
  - 代码验证
    - ```rust
      fn square(x: i32) -> i32 { x * x }
      ```
#### 延伸阅读
##### 进一步讨论
###### 术语表
The **Strong** and _Emphasis_ styles.  $\int_0^1 t^2\,dt = \frac{1}{3}$
"""


def ink(image, box, dark=False):
    hist = image.crop(box).convert("L").histogram()
    return sum(hist[110:] if dark else hist[:192])


class Equations(Case):
    def frame(self, label):
        self.run("xdotool", "mousemove", "--window", self.window, "340", "460")
        sleep(0.6)
        return self.shot(label)

    def check(self, step, ok, **data):
        self.record["checks"].append({"step": step, "ok": bool(ok), **data})
        require(ok, f"{step}: {data}")

    def equations(self):
        self.record["equations_sha256"] = digest(Path(__file__).read_bytes())
        self.seed(DOCUMENT)
        path = self.vault / "preferences.json"
        for theme in ("light", "dark"):
            dark = theme == "dark"
            path.write_text(json.dumps({"theme": theme, "chinese": True}))
            with self.open():
                self.resize(1360, 910)
                self.key("ctrl+Home")
                frame = self.frame(theme)
                # Same editor right margin, including the nested bullet. No
                # extra labels on single-dollar or embedded double-dollar math.
                nums = [
                    ink(frame, (1230, y - 12, 1278, y + 12), dark)
                    for y in (234, 327, 475)
                ]
                self.check(
                    theme + "_numbers",
                    min(nums) > 15
                    and sum(nums) == ink(frame, (1230, 95, 1278, 524), dark),
                    ink=nums,
                )
                sigma = ink(frame, (914, 225, 932, 248), dark)
                theta = ink(frame, (932, 215, 951, 235), dark)
                self.check(
                    theme + "_greek_script",
                    min(sigma, theta) > 8,
                    base=sigma,
                    script=theta,
                )
                self.check(
                    theme + "_list", ink(frame, (893, 451, 1065, 493), dark) > 170
                )
                # Green is the color of an unrendered source math span. A
                # rounded baseline previously turned b=4 back into $b=4$.
                snippet = frame.crop((686, 494, 1032, 525)).convert("RGB")
                green = sum(
                    n
                    for n, (r, g, b) in snippet.getcolors(65536)
                    if g > r + 55 and g > b + 16
                )
                self.check(theme + "_inline_three", green == 0, green=green)
                self.expect(theme + "_unchanged", [DOCUMENT])
                if dark:
                    continue
                # Check six distinct heading hues plus bold and italic spans.
                colors = [
                    0x163F39,
                    0x176355,
                    0x32605D,
                    0x425871,
                    0x685149,
                    0x705728,
                    0x8B3F23,
                    0x61517E,
                ]
                counts = []
                for color, y in zip(
                    colors, [116, 197, 387, 607, 638, 667, 152, 152], strict=True
                ):
                    sample = frame.crop((590, y - 13, 846, y + 13)).convert("RGB")
                    rgb = color.to_bytes(3, "big")
                    counts.append(
                        sum(
                            n
                            for n, pixel in sample.getcolors(65536)
                            if max(abs(x - y) for x, y in zip(pixel, rgb, strict=True))
                            < 15
                        )
                    )
                self.check("syntax_colors", min(counts) > 4, pixels=counts)
                self.click(974, 476)
                self.frame("list-source")
                self.type_text("k")
                self.expect("click_list", [DOCUMENT.replace("a^2 + b^2", "ka^2 + b^2")])
                self.key("ctrl+z", "ctrl+Home")
                self.frame("list-undo")
                self.click(926, 232)
                self.type_text("k")
                self.expect(
                    "click_sigma", [DOCUMENT.replace(r"$$\sigma", r"$$k\sigma")]
                )
                self.key("ctrl+z", "ctrl+Home")
                self.frame("sigma-undo")
                self.click(603, 450)
                folded = self.frame("folded")
                self.check(
                    "hide_grandchildren", ink(folded, (1230, 415, 1278, 525)) == 0
                )
                self.click(603, 450)
                self.resize(940, 850)
                narrow = self.frame("narrow")
                self.check(
                    "numbers_after_resize",
                    ink(narrow, (860, 215, 909, 247)) > 15
                    and ink(narrow, (860, 455, 909, 493)) > 15,
                )
                self.expect("restore", [DOCUMENT])
        path.write_text(
            json.dumps(
                {"theme": "light", "chinese": True, "show_math_image_preview": False}
            )
        )
        with self.open():
            self.key("ctrl+Home")
            raw = self.frame("source")
            self.check("source_unnumbered", ink(raw, (1246, 187, 1278, 475)) == 0)
            self.expect("source_unchanged", [DOCUMENT])


if __name__ == "__main__":
    raise SystemExit(main(Equations, ("equations",)))
