use crate::model::SheetId;
use ropey::Rope;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

/// UTF-8 byte offset within a sheet's source text.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct ByteOffset(pub usize);

impl ByteOffset {
    pub const ZERO: Self = Self(0);

    pub fn as_usize(self) -> usize {
        self.0
    }
}

/// UTF-16 code unit offset (used by IME protocols such as Wayland text-input / GPUI EntityInputHandler).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Utf16Offset(pub usize);

impl Utf16Offset {
    pub fn as_usize(self) -> usize {
        self.0
    }
}

/// Extended grapheme cluster index (UAX #29).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct GraphemeIndex(pub usize);

/// Directional bias for an anchor when an edit occurs at its exact position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AnchorBias {
    Left,
    Right,
}

/// Visual caret affinity at soft-wrap line boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaretAffinity {
    Upstream,
    #[default]
    Downstream,
}

/// Stable cross-edit anchor referencing a position inside a sheet.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Anchor {
    pub sheet_id: SheetId,
    pub offset: ByteOffset,
    pub bias: AnchorBias,
}

impl Anchor {
    pub fn new(sheet_id: SheetId, offset: ByteOffset, bias: AnchorBias) -> Self {
        Self {
            sheet_id,
            offset,
            bias,
        }
    }

    /// Relocate this anchor across a single text edit `[edit_start, edit_end) -> replacement_len`.
    pub fn relocate(
        &self,
        edit_start: ByteOffset,
        edit_end: ByteOffset,
        replacement_len: usize,
    ) -> Self {
        Self {
            sheet_id: self.sheet_id.clone(),
            offset: relocate_offset(
                self.offset,
                self.bias,
                edit_start,
                edit_end,
                replacement_len,
            ),
            bias: self.bias,
        }
    }
}

/// Relocate a byte offset with a given bias across `[edit_start, edit_end) -> replacement_len`.
pub fn relocate_offset(
    offset: ByteOffset,
    bias: AnchorBias,
    edit_start: ByteOffset,
    edit_end: ByteOffset,
    replacement_len: usize,
) -> ByteOffset {
    let pos = offset.0;
    let a = edit_start.0;
    let b = edit_end.0;
    if pos < a {
        ByteOffset(pos)
    } else if pos > b {
        ByteOffset(pos + replacement_len - (b - a))
    } else {
        match bias {
            AnchorBias::Left => ByteOffset(a),
            AnchorBias::Right => ByteOffset(a + replacement_len),
        }
    }
}

/// Returns true iff `byte_offset` lies on an extended grapheme cluster boundary in `text`.
pub fn is_grapheme_boundary(text: &str, byte_offset: usize) -> bool {
    if byte_offset == 0 || byte_offset == text.len() {
        return true;
    }
    if byte_offset > text.len() || !text.is_char_boundary(byte_offset) {
        return false;
    }
    text.grapheme_indices(true)
        .any(|(idx, _)| idx == byte_offset)
}

/// Clamp any byte offset down to the nearest valid extended grapheme cluster boundary <= `byte_offset`.
pub fn clamp_to_grapheme_boundary(text: &str, byte_offset: usize) -> usize {
    if byte_offset >= text.len() {
        return text.len();
    }
    let mut last = 0usize;
    for (idx, _) in text.grapheme_indices(true) {
        if idx > byte_offset {
            break;
        }
        last = idx;
    }
    last
}

/// Previous extended grapheme boundary strictly before `byte_offset` (or 0).
pub fn prev_grapheme_boundary(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    let mut prev = 0usize;
    for (idx, _) in text.grapheme_indices(true) {
        if idx >= clamped {
            break;
        }
        prev = idx;
    }
    prev
}

/// Next extended grapheme boundary strictly after `byte_offset` (or `text.len()`).
pub fn next_grapheme_boundary(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    for (idx, g) in text.grapheme_indices(true) {
        let end = idx + g.len();
        if end > clamped {
            return end;
        }
    }
    text.len()
}

/// Convert a UTF-8 byte offset in a `Rope` to a UTF-16 code unit offset.
pub fn byte_to_utf16(rope: &Rope, byte_offset: ByteOffset) -> Utf16Offset {
    let clamped = byte_offset.0.min(rope.len_bytes());
    let char_idx = rope.byte_to_char(clamped);
    Utf16Offset(rope.char_to_utf16_cu(char_idx))
}

/// Convert a UTF-16 code unit offset in a `Rope` to a UTF-8 byte offset.
pub fn utf16_to_byte(rope: &Rope, utf16_offset: Utf16Offset) -> ByteOffset {
    let clamped = utf16_offset.0.min(rope.len_utf16_cu());
    let char_idx = rope.utf16_cu_to_char(clamped);
    ByteOffset(rope.char_to_byte(char_idx))
}
