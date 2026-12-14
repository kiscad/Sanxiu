//! Pure domain model, text coordinates, anchors, and transactions for writer.
//! This crate intentionally does NOT depend on GPUI, SQLite, filesystem, or network.

pub mod coords;
pub mod model;
pub mod transaction;

pub use coords::{
    Anchor, AnchorBias, ByteOffset, CaretAffinity, GraphemeIndex, Utf16Offset, byte_to_utf16,
    clamp_to_grapheme_boundary, is_grapheme_boundary, next_grapheme_boundary,
    prev_grapheme_boundary, utf16_to_byte,
};
pub use model::{
    ActionId, AssetHash, ExportExclusion, ExportPlan, GroupId, HeadingId, InlineObject, ObjectId,
    ObjectKind, Revision, Selection, SheetId, SheetSnapshot, SpaceId, SubDocument,
};
pub use transaction::{
    CoreError, EditTransaction, HistoryStack, MergePlan, ObjectOp, SplitResult, TextEdit,
    TransactionId, apply_transaction, merge_sheets, split_sheet,
};
