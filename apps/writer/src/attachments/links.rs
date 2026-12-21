//! This panel is the only opt-in filesystem probe for links in a managed note.
//! Scanning examines metadata. Copying bytes takes a separate user action.
use super::*;
use drop_files::{FileLink, prepare};
use std::{ops::Range, path::Path};
use writer_core::{ObjectOp, xl::markdown_destinations};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Web,
    Internal,
    Asset,
    Absolute,
    Relative,
}
#[derive(Clone)]
enum Site {
    Text(Range<usize>),
    Object(ObjectId, usize),
}

pub(super) struct Link {
    pub raw: String,
    pub kind: Kind,
    pub path: Option<PathBuf>,
    pub found: Option<bool>,
    site: Site,
}

pub(super) struct Panel {
    pub request: uuid::Uuid,
    pub target: Target,
    pub rows: Vec<Link>,
    pub message: String,
    pub busy: bool,
}

fn decode_path(raw: &str) -> Option<String> {
    let mut result = Vec::new();
    let mut bytes = raw.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            result.push((hi * 16 + lo) as u8);
        } else {
            result.push(b);
        }
    }
    String::from_utf8(result)
        .ok()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
}
pub(super) fn classify(raw: &str, base: &Path) -> (Kind, Option<PathBuf>) {
    if raw.starts_with("asset://") {
        return (Kind::Asset, None);
    }
    if raw.starts_with('#') || raw.starts_with("writer-local:") {
        return (Kind::Internal, None);
    }
    let (file, raw) = if let Some(v) = raw.strip_prefix("file://") {
        if !v.starts_with('/') {
            return (Kind::Absolute, None);
        }
        (true, v)
    } else {
        if raw.starts_with("//")
            || raw.split_once(':').is_some_and(|(s, _)| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
            })
        {
            return (Kind::Web, None);
        }
        (false, raw)
    };
    let raw = raw.split(['?', '#']).next().unwrap_or("");
    let kind = if file || raw.starts_with('/') || raw.starts_with("~/") {
        Kind::Absolute
    } else {
        Kind::Relative
    };
    let Some(decoded) = decode_path(raw) else {
        return (kind, None);
    };
    if let Some(rest) = decoded.strip_prefix("~/") {
        return (
            kind,
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest)),
        );
    }
    let path = PathBuf::from(decoded);
    if kind == Kind::Relative {
        if path.is_absolute() {
            return (kind, None);
        }
        (kind, Some(base.join(path)))
    } else {
        (kind, Some(path))
    }
}

/// Enumerate and optionally replace a single URL within a structured object.
/// The ordinal is stable under the checked snapshot precondition.
fn visit_kind(kind: &mut ObjectKind, f: &mut impl FnMut(&str) -> Option<String>) {
    fn source(
        s: &mut String,
        objects: &mut [InlineObject],
        f: &mut impl FnMut(&str) -> Option<String>,
    ) {
        for r in markdown_destinations(s).into_iter().rev() {
            if objects
                .iter()
                .any(|o| o.start.0 < r.end && r.start < o.end.0)
            {
                continue;
            }
            if let Some(value) = f(&s[r.clone()]) {
                for obj in objects.iter_mut().filter(|o| o.start.0 >= r.end) {
                    obj.start.0 = obj.start.0 - r.len() + value.len();
                    obj.end.0 = obj.end.0 - r.len() + value.len();
                }
                s.replace_range(r, &value);
            }
        }
    }
    match kind {
        ObjectKind::Link { url: Some(url), .. } | ObjectKind::Video { url, .. } => {
            if let Some(value) = f(url) {
                *url = value;
            }
        }
        ObjectKind::Footnote { body } | ObjectKind::Annotation { note: body } => {
            source(&mut body.source, &mut body.objects, f);
            for obj in &mut body.objects {
                visit_kind(&mut obj.kind, f);
            }
        }
        ObjectKind::Table { rows, .. } => {
            for cell in rows
                .iter_mut()
                .flatten()
                .filter(|cell| !cell.is_placeholder)
            {
                source(&mut cell.text, &mut [], f);
            }
        }
        _ => {}
    }
}

pub(super) fn scan(sheet: &SheetSnapshot, base: &Path, store: &WriterStore) -> Vec<Link> {
    let mut rows = Vec::new();
    let mut collect = |raw: &str, site| {
        let (kind, path) = classify(raw, base);
        let found = match kind {
            Kind::Web | Kind::Internal => None,
            Kind::Asset => {
                let hash = raw
                    .strip_prefix("asset://")
                    .unwrap_or("")
                    .split('.')
                    .next()
                    .unwrap_or("");
                Some(store.assets().verify_blob(hash).unwrap_or(false))
            }
            _ => Some(
                path.as_ref()
                    .is_some_and(|p| p.symlink_metadata().is_ok_and(|m| m.is_file())),
            ),
        };
        rows.push(Link {
            raw: raw.to_string(),
            kind,
            path,
            found,
            site,
        });
    };
    let text = sheet.text_string();
    for r in markdown_destinations(&text) {
        if sheet
            .objects
            .iter()
            .any(|o| o.start.0 < r.end && r.start < o.end.0)
        {
            continue;
        }
        collect(&text[r.clone()], Site::Text(r));
    }
    for obj in &sheet.objects {
        let mut i = 0;
        visit_kind(&mut obj.kind.clone(), &mut |url| {
            collect(url, Site::Object(obj.id.clone(), i));
            i += 1;
            None
        });
    }
    rows.sort_by_key(|l| match l.found {
        Some(false) => 0,
        Some(true) => 1,
        None => 2,
    });
    rows
}
impl Link {
    fn edit(&self, s: &EditorSession, uri: &str) -> Option<EditTransaction> {
        let tx = match &self.site {
            Site::Text(r) => EditTransaction::simple_text(
                &s.snapshot,
                writer_core::TextEdit::replace(ByteOffset(r.start), ByteOffset(r.end), uri),
                s.selection,
                Selection::caret(ByteOffset(r.start + uri.len())),
                false,
                "repair file link",
            ),
            Site::Object(id, i) => {
                let mut kind = s.snapshot.object_by_id(id)?.kind.clone();
                let mut n = 0;
                visit_kind(&mut kind, &mut |old| {
                    let match_here = n == *i && self.raw == old;
                    n += 1;
                    match_here.then(|| uri.to_string())
                });
                EditTransaction {
                    id: writer_core::TransactionId::generate(),
                    base_rev: s.snapshot.rev,
                    base_content: Some(s.snapshot.content_id()),
                    edits: Vec::new(),
                    object_ops: vec![ObjectOp::UpdateKind {
                        id: id.clone(),
                        kind,
                    }],
                    selection_before: s.selection,
                    selection_after: s.selection,
                    mergeable: false,
                    label: "repair file link".to_string(),
                }
            }
        };
        Some(tx)
    }
}
impl WriterWorkspace {
    pub(crate) fn open_file_links(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) || self.command_target().is_none() {
            return;
        }
        let editor = self.target_editor_session(self.active_editor_pane);
        let Some(target) = Target::new(self, editor, cx) else {
            return;
        };
        let sheet = target.editor.read(cx).snapshot.clone();
        let base = self.data_root.clone();
        let store = self.store.clone();
        let request = uuid::Uuid::new_v4();
        self.attachments.links = Some(Panel {
            request,
            target,
            rows: vec![],
            busy: true,
            message: self
                .ui
                .text("Checking this note…", "正在检查当前笔记…")
                .into(),
        });
        let job = cx.background_spawn(async move { scan(&sheet, &base, &store) });
        cx.spawn(async move |this, cx| {
            let rows = job.await;
            let _ = this.update(cx, |s, cx| {
                if let Some(panel) = s
                    .attachments
                    .links
                    .as_mut()
                    .filter(|p| p.request == request)
                {
                    panel.rows = rows;
                    panel.busy = false;
                    panel.message.clear();
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn repair_file_link(&mut self, idx: usize, copy: bool, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.attachments.links else {
            return;
        };
        let Some(row) = panel.rows.get(idx) else {
            return;
        };
        if panel.busy || !matches!(row.kind, Kind::Absolute | Kind::Relative) {
            return;
        }
        let request = panel.request;
        let current = (copy && row.found == Some(true))
            .then(|| row.path.clone())
            .flatten();
        let picker = current.is_none().then(|| {
            cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(
                    self.ui
                        .text("Select replacement file", "选择替代文件")
                        .into(),
                ),
            })
        });
        panel.busy = true;
        panel.message = self.ui.text("Preparing file…", "正在准备文件…").into();
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let result: Result<Option<FileLink>, String> = async {
                let path = if let Some(picker) = picker {
                    picker
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?
                        .and_then(|v| v.into_iter().next())
                } else {
                    current
                };
                let Some(path) = path else {
                    return Ok(None);
                };
                if !this
                    .update(cx, |s, _| {
                        s.attachments
                            .links
                            .as_ref()
                            .is_some_and(|p| p.request == request)
                    })
                    .unwrap_or(false)
                {
                    return Ok(None);
                }
                cx.background_spawn(async move { prepare(&store, &path, copy) })
                    .await
                    .map(Some)
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                let Some(panel) = s
                    .attachments
                    .links
                    .as_ref()
                    .filter(|p| p.request == request)
                else {
                    return;
                };
                let target = panel.target.clone();
                let message = match result {
                    Ok(Some(file)) => {
                        let edit = panel.rows[idx].edit(target.editor.read(cx), &file.uri);
                        let import = Import {
                            text: file.uri,
                            assets: file.asset.into_iter().collect(),
                        };
                        if edit.is_some_and(|tx| s.commit_import(&target, &import, tx, cx)) {
                            s.attachments.links = None;
                            s.status_banner =
                                s.ui.text("Link updated · Undo available", "已更新链接，可撤销")
                                    .into();
                            cx.notify();
                            return;
                        }
                        s.ui.text("Note changed. Check it again.", "笔记已变更，请重新检查。")
                            .into()
                    }
                    Err(e) => e,
                    Ok(None) => String::new(),
                };
                if let Some(p) = &mut s.attachments.links {
                    p.busy = false;
                    p.message = message;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
