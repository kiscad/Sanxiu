use serde::{Deserialize, Serialize};

/// Untrusted input shared by the desktop and the browser host.
/// No local path, database key, or filesystem resource identifier is accepted.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureInput {
    pub request_id: String,
    pub url: String,
    pub title: String,
    pub author: String,
    pub published: String,
    pub platform: String,
    pub scope: String,
    pub note: String,
    pub text: String,
    pub blocks: Vec<Block>,
    pub gaps: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Block {
    pub kind: String,
    pub text: String,
    pub url: String,
    pub level: u8,
    pub author: String,
    pub published: String,
    pub post_id: String,
    pub parent_id: String,
    pub relation: String,
    /// A base64 payload on input. On read, an opaque content hash or empty.
    pub image: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Receipt {
    pub request_id: String,
    pub source_id: String,
    pub revision_id: String,
    pub scope: String,
    pub missing_images: usize,
    pub saved_images: usize,
    /// Reused an existing revision, not a request replay.
    pub duplicate: bool,
    pub undone: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Filter {
    pub query: String,
    /// inbox (default), archived, trash, all, titles, unread, reading, read, incomplete, link.
    pub view: String,
    pub platform: String,
    pub project: String,
    pub history: bool,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Summary {
    pub source_id: String,
    pub revision_id: String,
    pub request_id: String,
    pub title: String,
    pub author: String,
    pub platform: String,
    pub published: String,
    pub url: String,
    pub scope: String,
    pub preview: String,
    pub note: String,
    pub saved_at: i64,
    pub missing_images: usize,
    pub saved_images: usize,
    pub versions: usize,
    pub state: String,
    pub archived: bool,
    pub trashed: bool,
    pub block: usize,
    pub offset: usize,
    pub hit: Option<Selection>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Article {
    pub summary: Summary,
    pub blocks: Vec<Block>,
    pub gaps: Vec<String>,
    pub notes: Vec<String>,
    pub projects: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Selection {
    pub block: usize,
    /// Half-open UTF-8 byte range in the immutable logical block text.
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Anchor {
    pub id: String,
    pub source_id: String,
    pub revision_id: String,
    pub ranges: Vec<Selection>,
    pub quote: String,
    pub comment: String,
    pub citation: bool,
}
