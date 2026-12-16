"""Compare real Fcitx5 popup geometry against synthetic Wayland screenshot pairs."""

import re
import sys
from pathlib import Path

from PIL import Image, ImageChops


def borders(mask, extent):
    """Locate both outer edges of two solid, parallel Fcitx border strips."""
    columns = [
        i
        for i in range(mask.width)
        if mask.crop((i, 0, i + 1, mask.height)).histogram()[255] >= 0.82 * extent
    ]
    # Discard isolated one-pixel rules from the underlying table or editor.
    strips = [i for i in columns if i + 1 in columns]
    if not strips:
        raise SystemExit("Missing candidate border")
    return strips[0], strips[-1] + 2


root = Path(sys.argv[1])
events = (root / "protocol.txt").read_text()
rects = (root / "rects.txt").read_text()
pairs = re.findall(
    r"^((?:foot|table|factor)-[.0-9]+-pre)\n.*?set_cursor_rectangle\((.*?)\)\n"
    r".*?text_input_rectangle\((.*?)\)\n.*?damage\((.*?)\)",
    rects,
    re.MULTILINE,
)
expected = [
    f"{kind}-{scale}-pre"
    for kind in ("foot", "table", "factor")
    for scale in ("1.25", "1.5", "2", "1")
]
if [pair[0] for pair in pairs] != expected:
    raise SystemExit("Incomplete popup rectangles. Check compositor and Fcitx5 support")
scales = [int(n) for n in re.findall(r"preferred_scale\((\d+)\)", events)]
if scales[-12:] != [150, 180, 240, 120] * 3:
    raise SystemExit("Unexpected fractional scale sequence")
print(
    "step\tcursor\tpopup_relative\tpredicted_x\tpredicted_y\tmeasured_x\tmeasured_y\twidth\theight"
)
for label, cur, ime, damage in pairs:
    scale = float(label.split("-")[1])
    x, y, w, h = map(int, cur.split(","))
    ix, iy, iw, ih = map(int, ime.split(","))
    _, _, width, height = map(int, damage.split(","))
    if (ix, iy, iw, ih) != (0, -h, w, h) or width < 220 * scale or height < 24 * scale:
        raise SystemExit(f"{label} unexpected popup geometry")
    left, top = (x - ix) * scale, (y - iy) * scale
    before = Image.open(root / (label.removesuffix("-pre") + ".png")).convert("RGB")
    after = Image.open(root / (label + ".png")).convert("RGB")
    # A temporary IME status bubble can already occupy the leftmost part of
    # the candidate frame in the baseline. Measure all four grey edges on
    # the actual popup. Use differencing only to verify changed content.
    x0, y0 = round(left) - 6, round(top) - 6
    region = (x0, y0, x0 + width + 12, y0 + height + 12)
    mask = (
        after.crop(region).convert("L").point(lambda g: 255 if 180 <= g <= 237 else 0)
    )
    x1, x2 = borders(mask, height)
    y1, y2 = borders(mask.transpose(Image.Transpose.TRANSPOSE), width)
    measured_x, measured_y = x0 + x1, y0 + y1
    if abs(x2 - x1 - width) > 3 or abs(y2 - y1 - height) > 3:
        raise SystemExit(f"{label} incorrect candidate dimensions")
    box = (measured_x, measured_y, x0 + x2, y0 + y2)
    diff = ImageChops.difference(before.crop(box), after.crop(box)).convert("L")
    if sum(diff.histogram()[15:]) < width * height * 0.05:
        raise SystemExit(f"{label} candidate content did not change")
    if max(abs(measured_y - top), abs(measured_x - left)) > 1.5:
        raise SystemExit(f"{label} popup origin does not match reported cursor")
    print(label, cur, ime, left, top, measured_x, measured_y, width, height, sep="\t")
