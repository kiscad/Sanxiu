# /// script
# dependencies = ["fonttools==4.69.1"]
# ///
"""Regenerate SanxiuTracking.ttf with `uv run generate_tracking_font.py`.

The Rust build embeds the checked-in font. Only regeneration needs fontTools.
"""

from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen


def main() -> None:
    font = FontBuilder(1000, isTTF=True)
    # GPUI on Linux requires an 'm' metric when registering a fallback face.
    # It always resolves ASCII using the primary face. Only the private glyph
    # contributes an advance in the editor, 40/1000 em between Han characters.
    names = [".notdef", "m", "hanGap"]
    font.setupGlyphOrder(names)
    font.setupCharacterMap({0x6D: "m", 0x10FFFD: "hanGap"})
    font.setupGlyf({name: TTGlyphPen(None).glyph() for name in names})
    font.setupHorizontalMetrics({".notdef": (0, 0), "m": (800, 0), "hanGap": (40, 0)})
    font.setupHorizontalHeader(ascent=800, descent=-200)
    font.setupOS2(
        sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200
    )
    family = "Sanxiu Tracking"
    font.setupNameTable(
        {
            "familyName": family,
            "styleName": "Regular",
            "fullName": family,
            "uniqueFontIdentifier": family,
            "psName": "SanxiuTracking",
        }
    )
    font.setupPost()
    font.setupMaxp()
    # Fixed OpenType timestamps make the binary reproducible.
    font.font.recalcTimestamp = False
    font.font["head"].created = font.font["head"].modified = 3849033600
    font.save(Path(__file__).resolve().with_name("SanxiuTracking.ttf"))


if __name__ == "__main__":
    main()
