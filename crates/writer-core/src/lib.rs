//! Pure domain model, text coordinates, anchors, and transactions for writer.
//! This crate intentionally does NOT depend on GPUI, SQLite, filesystem, or network.

pub mod coords;
pub mod filter;
pub mod library_ops;
pub mod markup_config;
pub mod model;
pub mod search;
pub mod shortcuts;
pub mod stats;
pub mod transaction;
pub mod xl;

pub use coords::{
    Anchor, AnchorBias, ByteOffset, CaretAffinity, GraphemeIndex, Utf16Offset, byte_to_utf16,
    clamp_to_grapheme_boundary, is_grapheme_boundary, next_grapheme_boundary,
    prev_grapheme_boundary, utf16_to_byte,
};
pub use filter::{FilterCombinator, FilterCondition, FilterDefinition, TextFieldScope};
pub use library_ops::{
    KeybindingConflict, KeybindingRegistry, MULTI_SELECT_VIEW_CAP, MultiSelectProjection, SortMode,
    project_multi_selection,
};
pub use markup_config::MarkupDefinition;
pub use model::{
    ActionId, AssetHash, ExportExclusion, ExportPlan, GroupId, HeadingId, InlineObject, ObjectId,
    ObjectKind, Revision, Selection, SheetId, SheetSnapshot, SpaceId, SubDocument, TableCell,
};
pub use search::{
    MatchField, QuickOpenCandidate, SearchHit, SearchOptions, build_replace_all_edits,
    find_in_sheet, rank_quick_open,
};
pub use shortcuts::CommandId;
pub use stats::{
    GoalDirection, GoalProgress, GoalUnit, ProofreadSuggestion, SessionHistory, StandardPageConfig,
    TextStatistics, WritingGoal, compute_sheet_statistics, compute_text_statistics,
    extract_countable_text,
};
pub use transaction::{
    CoreError, EditTransaction, HistoryStack, MergePlan, ObjectOp, SplitResult, TextEdit,
    TransactionId, apply_transaction, merge_sheets, split_sheet,
};
pub use xl::{
    BlockKind, CodeLineRole, ExtractedHeading, InlineSpanKind, ParsedBlock, ParsedDocument,
    SemanticSpan, parse_xl, parse_xl_str, wrap_selection_text,
};
