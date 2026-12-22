use crate::coords::{ByteOffset, CaretAffinity};
use ropey::Rope;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SpaceId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GroupId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SheetId(pub String);

impl SheetId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ObjectId(pub String);

impl ObjectId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HeadingId(pub String);

impl HeadingId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AssetHash(pub String);

/// Presentation hints for content-addressed bytes. Neither field is a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMetadata {
    pub name: String,
    pub mime: String,
}

/// Monotonically increasing sheet revision. Undo ALWAYS advances the revision.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Revision(pub u64);

impl Revision {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Embedded sub-document used by footnotes and annotations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubDocument {
    pub source: String,
    pub objects: Vec<InlineObject>,
}

impl SubDocument {
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            objects: Vec::new(),
        }
    }
}

/// Table cell distinguishing real user text from placeholder sample text (X20: placeholders never export).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableCell {
    pub text: String,
    pub is_placeholder: bool,
}

impl TableCell {
    pub fn placeholder(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_placeholder: true,
        }
    }

    pub fn value(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_placeholder: false,
        }
    }
}

/// Structured payload for an inline object attached to a source byte range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObjectKind {
    Footnote {
        body: SubDocument,
    },
    Annotation {
        note: SubDocument,
    },
    Image {
        asset: Option<AssetHash>,
        caption: String,
    },
    Video {
        url: String,
        caption: String,
    },
    Link {
        target_heading: Option<HeadingId>,
        url: Option<String>,
        fallback_label: String,
    },
    Equation {
        latex: String,
        is_block: bool,
    },
    Table {
        caption: String,
        rows: Vec<Vec<TableCell>>,
    },
}

/// An inline object bound to a half-open source byte range `[start, end)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineObject {
    pub id: ObjectId,
    pub start: ByteOffset,
    pub end: ByteOffset,
    pub kind: ObjectKind,
}

impl InlineObject {
    pub fn byte_range(&self) -> Range<usize> {
        self.start.0..self.end.0
    }

    pub fn display_badge(&self) -> &'static str {
        match &self.kind {
            ObjectKind::Footnote { .. } => "〔脚注〕",
            ObjectKind::Annotation { .. } => "〔批注〕",
            ObjectKind::Image { .. } => "〔图片〕",
            ObjectKind::Video { .. } => "〔视频〕",
            ObjectKind::Link { .. } => "〔链接〕",
            ObjectKind::Equation { .. } => "〔公式〕",
            ObjectKind::Table { .. } => "〔表格〕",
        }
    }

    /// X20: Construct a default 3-column x 4-row table filled with non-exporting placeholder cells.
    pub fn default_table(id: ObjectId, start: ByteOffset, end: ByteOffset) -> Self {
        Self::table_with_size(id, start, end, 4, 3)
    }

    /// Construct the compact table used by the editor's new-table command.
    pub fn default_editor_table(id: ObjectId, start: ByteOffset, end: ByteOffset) -> Self {
        Self::table_with_size(id, start, end, 2, 2)
    }

    fn table_with_size(
        id: ObjectId,
        start: ByteOffset,
        end: ByteOffset,
        row_count: usize,
        column_count: usize,
    ) -> Self {
        let rows = (0..row_count)
            .map(|r| {
                (0..column_count)
                    .map(|c| TableCell::placeholder(format!("示例{}-{}", r + 1, c + 1)))
                    .collect()
            })
            .collect();
        Self {
            id,
            start,
            end,
            kind: ObjectKind::Table {
                caption: String::new(),
                rows,
            },
        }
    }
}

/// Directional text selection in source UTF-8 byte coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Selection {
    pub anchor: ByteOffset,
    pub head: ByteOffset,
    pub affinity: CaretAffinity,
}

impl Selection {
    pub fn caret(offset: ByteOffset) -> Self {
        Self {
            anchor: offset,
            head: offset,
            affinity: CaretAffinity::Downstream,
        }
    }

    pub fn range(anchor: ByteOffset, head: ByteOffset) -> Self {
        Self {
            anchor,
            head,
            affinity: CaretAffinity::Downstream,
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.anchor == self.head
    }

    pub fn is_reversed(&self) -> bool {
        self.head < self.anchor
    }

    pub fn ordered_range(&self) -> Range<ByteOffset> {
        if self.anchor <= self.head {
            self.anchor..self.head
        } else {
            self.head..self.anchor
        }
    }

    pub fn ordered_usize(&self) -> Range<usize> {
        let r = self.ordered_range();
        r.start.0..r.end.0
    }
}

/// Immutable structural-sharing snapshot of a sheet at a specific revision.
#[derive(Debug, Clone)]
pub struct SheetSnapshot {
    pub id: SheetId,
    /// Part of the persisted note link identity. New, detached snapshots
    /// acquire this on insertion and ordinary text edits preserve it.
    pub created_at: Option<i64>,
    /// Local preview permissions provided by the store. They are neither
    /// editable content nor evidence that a file exists on another machine.
    pub bound_assets: Arc<BTreeSet<String>>,
    pub group_id: GroupId,
    pub rev: Revision,
    pub markup: String,
    pub material: bool,
    pub favorite: bool,
    pub rope: Rope,
    pub objects: Vec<InlineObject>,
}

impl SheetSnapshot {
    pub fn new(id: SheetId, group_id: GroupId, source: &str) -> Self {
        Self {
            id,
            created_at: None,
            bound_assets: Default::default(),
            group_id,
            rev: Revision(0),
            markup: "xl-v1".to_string(),
            material: false,
            favorite: false,
            rope: Rope::from_str(source),
            objects: Vec::new(),
        }
    }

    /// Identify the exact content an editing intent refers to. Do not include
    /// presentation metadata (pin, favorite, group) or the separate revision
    /// counter: undo can legitimately return to identical text at a later rev.
    pub fn content_id(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"sanxiu/edit-base/v1");
        for bytes in [self.id.0.as_bytes(), self.markup.as_bytes()] {
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        hash.update((self.rope.len_bytes() as u64).to_le_bytes());
        for chunk in self.rope.chunks() {
            hash.update(chunk.as_bytes());
        }
        hash.update(
            serde_json::to_vec(&self.objects).expect("inline objects contain only JSON values"),
        );
        hash.finalize().into()
    }

    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    pub fn text_string(&self) -> String {
        self.rope.to_string()
    }

    pub fn object_at_offset(&self, offset: ByteOffset) -> Option<&InlineObject> {
        self.objects
            .iter()
            .find(|obj| offset >= obj.start && offset < obj.end)
    }

    pub fn object_by_id(&self, id: &ObjectId) -> Option<&InlineObject> {
        self.objects.iter().find(|obj| &obj.id == id)
    }
}

/// Stable action identifiers shared across menus, shortcuts, mouse, and CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActionId {
    SheetNew,
    SheetSplit,
    SheetGlue,
    SheetUnglue,
    SheetMerge,
    SheetCreateVersion,
    EditUndo,
    EditRedo,
    ObjectOpenFootnote,
    ObjectClosePopover,
    ExportPreview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportExclusion {
    pub id: SheetId,
    pub reason: String,
}

/// Frozen export plan contract shared by preview, file export, copy, and publishing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPlan {
    pub format: String,
    pub style: String,
    pub included_ids: Vec<SheetId>,
    pub excluded: Vec<ExportExclusion>,
    pub revisions: Vec<(SheetId, Revision)>,
}
