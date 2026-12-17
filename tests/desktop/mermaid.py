#!/usr/bin/env python3
"""Test inline Mermaid diagrams, size limits and editing in a private X11 window."""

import json
from pathlib import Path
from time import monotonic, sleep

from x11 import Case, digest, main, require

FLOW = """# 交付流程
```mermaid
flowchart TD
    A[收集需求] --> B[设计方案]
    B --> C[验证交互]
    B --> D[设计架构]
    C --> E[确定验收标准]
    D --> E
    E --> F[开发]
    F --> G[自动化测试]
    G --> H{验收通过？}
    H -->|实现问题| F
    H -->|设计问题| B
    H -->|通过| I[发布]
    I --> A
```
----
```rust
fn ready() -> bool { true }
```"""

CLASSES = """- 文库结构
  - ```mermaid
    classDiagram
      class Notebook {
        +String title
        +open()
      }
      class Sheet {
        +String text
        +save()
      }
      Notebook "1" *-- "*" Sheet
    ```
----
End"""


def diagram_region(frame):
    # The divider after the fence measures the actual content column and
    # ensures the whole preview fits above the bottom toolbar.
    x = frame.width - 200
    pixels = frame.load()
    for y in range(frame.height - 44, 150, -1):
        rule = pixels[x, y]
        if rule == pixels[x, y - 1] or rule == pixels[x, y + 1]:
            continue
        left, right = x, x + 1
        while left > 0 and pixels[left - 1, y] == rule:
            left -= 1
        while right < frame.width and pixels[right, y] == rule:
            right += 1
        if right - left > 300:
            return left, 150, right, y
    raise AssertionError("The divider after the diagram is outside the viewport")


def ink(area, dark):
    # Ignore subtle card fills, borders, guides and active-row tints.
    return area.convert("L").point(
        lambda c: 255 if (c > 80 if dark else c < 220) else 0
    )


class Mermaid(Case):
    def frame(self, label):
        self.run("xdotool", "mousemove", "--window", self.window, "180", "350")
        sleep(0.7)
        return self.shot(label).convert("RGB")

    def diagram(self, label, dark=False):
        image = self.frame(label)
        box = diagram_region(image)
        area = image.crop(box)
        # Both fixtures have several rectangular nodes near the middle of the
        # column. Test their long horizontal strokes so the same source as
        # highlighted code cannot pass just because it has many lines of text.
        center = area.crop((area.width // 5, 24, area.width * 4 // 5, area.height))
        mask = ink(center, dark)
        rows = mask.tobytes()
        strokes = sum(
            b"\xff" * 24 in rows[offset : offset + mask.width]
            for offset in range(0, len(rows), mask.width)
        )
        ok = strokes >= 3 and box[3] < image.height - 65
        self.record["checks"].append(
            {"step": label, "bounds": box, "strokes": strokes, "ok": ok}
        )
        require(ok, f"{label}: {strokes} strokes in {box}")
        return image, box

    def viewer(self, initial, box):
        def content(label):
            # Exclude the viewer's toolbar and transient scrollbar. The
            # visible diagram should now occupy the middle of the window.
            frame = self.frame(label)
            area = frame.crop((18, 48, frame.width - 18, frame.height - 18))
            bounds = ink(area, False).getbbox()
            require(bounds, f"{label}: blank viewer")
            left, top, right, bottom = bounds
            require(
                abs((left + right) / 2 - area.width / 2) < area.width / 10,
                f"{label}: diagram not centered: {bounds}",
            )
            self.record["screenshots"][-1]["diagram_bounds"] = bounds
            return area, right - left, bottom - top

        before = self.rows()
        self.click(box[2] - 34, box[1] + 5)
        fit, width, height = content("viewer")
        require(height > box[3] - box[1], "Expand did not enlarge the flowchart")
        self.key("equal")
        _, larger, _ = content("zoom")
        require(larger > width * 1.15, "Zoom in did not enlarge the diagram")
        self.key("0")
        reset, _, _ = content("fit")
        require(reset.tobytes() == fit.tobytes(), "Fit did not restore the diagram")
        self.click(initial.width // 2 - 115, 22)
        _, smaller, _ = content("zoom-out")
        require(smaller < width * 0.9, "Zoom out did not shrink the diagram")
        self.click(initial.width // 2 + 36, 22)
        reset, _, _ = content("fit-click")
        require(reset.tobytes() == fit.tobytes(), "Clicking Fit did not restore scale")
        self.key("x", "Escape")
        closed, _ = self.diagram("closed")
        require(
            initial.crop(box).tobytes() == closed.crop(box).tobytes(),
            "Escape did not restore the inline preview",
        )
        self.expect("view_only", [FLOW])
        require(self.rows() == before, "The viewer changed the sheet revision")

    def flow(self):
        self.record["mermaid_sha256"] = digest(Path(__file__).read_bytes())
        self.seed(FLOW)
        for theme in ("light", "dark"):
            dark = theme == "dark"
            (self.vault / "preferences.json").write_text(
                json.dumps({"theme": theme, "chinese": True})
            )
            with self.open():
                self.key("ctrl+Home")
                initial, box = self.diagram(theme, dark)
                left, top, right, bottom = box
                # The Rust code below must still have a syntax-highlighted
                # body, a left line number and its language tag on the right.
                for x, width in [(left + 4, 24), (left + 32, 210), (right - 50, 50)]:
                    rust = initial.crop((x, bottom + 6, x + width, bottom + 50))
                    require(ink(rust, dark).getbbox(), "Missing Rust code or gutter")
                self.expect(theme + "_unchanged", [FLOW])
                if dark:
                    continue

                self.viewer(initial, box)
                self.click((left + right) // 2, (top + bottom) // 2)
                self.type_text("x")
                self.frame("source")
                deadline = monotonic() + 6
                while self.rows()[0][2] == FLOW and monotonic() < deadline:
                    sleep(0.06)
                edited = self.rows()[0][2]
                offset = edited.find("x")
                require(
                    FLOW.index("```mermaid") <= offset <= FLOW.index("\n----")
                    and edited == FLOW[:offset] + "x" + FLOW[offset:],
                    "Click did not enter Mermaid source",
                )
                self.key("ctrl+z", "ctrl+Home")
                self.expect("undo", [FLOW])
                restored, _ = self.diagram("restored")
                require(
                    restored.crop(box).tobytes() == initial.crop(box).tobytes(),
                    "Leaving the fence after undo changed the preview",
                )
                self.resize(1000, 620)
                _, narrow = self.diagram("narrow")
                require(narrow[3] < bottom, "Diagram did not shrink in a short window")

    def classes(self):
        self.record["mermaid_sha256"] = digest(Path(__file__).read_bytes())
        self.seed(CLASSES)
        with self.open():
            self.key("ctrl+Home")
            initial, box = self.diagram("nested")
            self.key("ctrl+Up")
            folded = self.frame("folded")
            require(
                not ink(folded.crop((700, 170, 1190, box[3])), False).getbbox(),
                "The folded outline still paints a class diagram",
            )
            self.key("ctrl+Down")
            restored, _ = self.diagram("expanded")
            require(
                initial.crop(box).tobytes() == restored.crop(box).tobytes(),
                "Expanding the outline changed the class diagram",
            )
            self.expect("fold_is_view_only", [CLASSES])


if __name__ == "__main__":
    raise SystemExit(main(Mermaid, ("flow", "classes")))
