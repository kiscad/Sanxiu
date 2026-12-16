#!/usr/bin/env python3
"""Real-window checks for structural lines, focus and inline styles."""

import json
from pathlib import Path
from time import sleep

from x11 import Case, digest, main, require

DOCUMENT = r"""# 城市里的候鸟
(toc)
## 迁徙路线
黄昏时，**苍鹭**掠过 _河面_。这一段记录这周在河边观察到的候鸟，先记下时间、地点和小群数量，再回看四月初的观察笔记。
----
### 明天的计划
- 晨间记录
  - 时间与样地
    - 第一处河滩
      - 记录水位
      - [ ] 标记落脚处
    - 第二处河滩
  - [x] 给相机充电
#### 统计脚本
```rust
fn count(flocks: &[usize]) -> usize {
    flocks.iter().sum()
}
```
##### 参考
> 选择安静的河段，留意水边的倒影。
> 下雨时沿木栈道返回。
###### 备忘
::重点::、||删去||、++行内备注++、[链接]、{批注}
%% 初稿笔记
~~ <span>原文</span>"""


class Elements(Case):
    def check(self, label, ok, **data):
        self.record["checks"].append({"step": label, "ok": bool(ok), **data})
        require(ok, f"{label}: {data}")

    def frame(self, label):
        self.run("xdotool", "mousemove", "--window", self.window, "325", "267")
        sleep(0.35)
        return self.shot(label).convert("RGB")

    def elements(self):
        self.seed(DOCUMENT)
        self.record["elements_sha256"] = digest(Path(__file__).read_bytes())
        for theme in ("light", "dark"):
            (self.vault / "preferences.json").write_text(
                json.dumps({"theme": theme, "chinese": True})
            )
            with self.open():
                self.resize(1360, 910)
                self.key("ctrl+Home")
                top = self.frame("title-" + theme)
                self.click(754, 379)
                outline = self.frame("outline-" + theme)
                bg = outline.getpixel((1193, 110))

                def changed(frame, box, bg=bg):
                    return sum(
                        n
                        for n, color in frame.crop(box).getcolors(65536)
                        if max(abs(c - b) for c, b in zip(color, bg, strict=True)) > 1
                    )

                # Fold buttons only show on hover. Every inactive hash really
                # disappears, even on a six-level heading in a dark window.
                ink = [
                    changed(outline, (511, y - 10, 583, y + 10))
                    for y in (116, 197, 321, 557, 657, 756)
                ]
                self.check(
                    theme + "_hidden_hashes",
                    max(ink) == 0 and changed(top, (553, 99, 585, 134)) > 60,
                    ink=ink,
                )
                self.check(theme + "_toc", changed(outline, (670, 140, 695, 165)) > 20)
                self.check(
                    theme + "_rule", changed(outline, (591, 275, 1271, 295)) == 680
                )
                self.check(
                    theme + "_item_focus",
                    changed(outline, (1190, 374, 1230, 385)) == 440
                    and changed(outline, (1190, 407, 1230, 415)) == 0
                    and top.getpixel((1193, 380)) == bg,
                )
                self.click(646, 229)
                paragraph = self.frame("paragraph-" + theme)
                self.check(
                    theme + "_wrapped_focus",
                    changed(paragraph, (1180, 248, 1240, 261)) == 780
                    and changed(paragraph, (1190, 374, 1230, 385)) == 0,
                )
                # Moving focus between paragraph and list leaves every other
                # row stationary, down to the bottom of the viewport.
                for start, end in [(99, 213), (270, 365), (398, 864)]:
                    rect = (535, start, 1280, end)
                    self.check(
                        f"{theme}_no_reflow_{start}",
                        outline.crop(rect).tobytes() == paragraph.crop(rect).tobytes(),
                    )
                self.click(927, 286)
                src = self.frame("divider-" + theme)
                self.check(
                    theme + "_rule_source", changed(src, (592, 278, 614, 289)) > 9
                )
                self.key("End")
                self.type_text("x")
                self.expect(theme + "_edit", [DOCUMENT.replace("----", "----x")])
                self.key("ctrl+z", "ctrl+Home")
                self.expect(theme + "_undo", [DOCUMENT])
                self.click(646, 197)
                heading = self.frame("heading-" + theme)
                self.check(
                    theme + "_show_h2", changed(heading, (529, 179, 583, 212)) > 50
                )
                self.click(659, 725)
                self.frame("quote-" + theme)
                self.expect(theme + "_unchanged", [DOCUMENT])


if __name__ == "__main__":
    raise SystemExit(main(Elements, ("elements",)))
