//! Import clipboard or dropped files off the UI thread and attach them only
//! when the exact editor snapshot and target still match the user's intent.
use super::*;
use gpui_kit::ClipboardEntry;
use writer_store::assets::PendingAsset;
use writer_ui::editor_session::PasteImages;

mod catalog;
pub(crate) mod drop_files;
mod links;
mod view;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Attachments {
    pub(super) pending: HashMap<writer_core::TransactionId, Vec<PendingAsset>>,
    busy: bool,
    drop_files: Option<drop_files::Batch>,
    links: Option<links::Panel>,
    catalog: Option<catalog::Panel>,
}

#[derive(Clone)]
pub(super) struct Target {
    pub(super) editor: Entity<EditorSession>,
    generation: u64,
    sheet: SheetId,
    rev: writer_core::Revision,
    content: [u8; 32],
    selection: Selection,
}

impl Target {
    pub(super) fn new(
        ws: &WriterWorkspace,
        editor: Entity<EditorSession>,
        cx: &Context<WriterWorkspace>,
    ) -> Option<Self> {
        if editor != ws.editor_session && ws.secondary_session.as_ref() != Some(&editor) {
            return None;
        }
        let s = editor.read(cx);
        if s.read_only || s.child_active() || s.ime_state.is_some() || ws.store.is_read_only() {
            return None;
        }
        let (rev, content, selection) = (s.snapshot.rev, s.snapshot.content_id(), s.selection);
        let sheet = s.snapshot.id.clone();
        Some(Self {
            sheet,
            editor,
            generation: ws.generation,
            rev,
            content,
            selection,
        })
    }

    pub(super) fn matches(&self, ws: &WriterWorkspace, cx: &Context<WriterWorkspace>) -> bool {
        Self::new(ws, self.editor.clone(), cx).is_some_and(|now| {
            now.sheet == self.sheet
                && now.generation == self.generation
                && now.rev == self.rev
                && now.content == self.content
                && now.selection == self.selection
        })
    }
}

struct Import {
    text: String,
    assets: Vec<PendingAsset>,
}

fn raster(bytes: &[u8]) -> Result<&'static str, String> {
    let invalid = || "Unreadable or unsupported image · 无法读取或不支持的图片".to_owned();
    let fmt = image::guess_format(bytes).map_err(|_| invalid())?;
    let ext = match fmt {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::WebP => "webp",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::Bmp => "bmp",
        image::ImageFormat::Tiff => "tiff",
        image::ImageFormat::Ico => "ico",
        image::ImageFormat::Qoi => "qoi",
        _ => return Err(invalid()),
    };
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 << 20);
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    reader.limits(limits);
    reader.decode().map_err(|_| invalid())?;
    Ok(ext)
}

fn paste_payload(
    store: &WriterStore,
    item: &ClipboardItem,
    needs_break: bool,
) -> Result<Import, String> {
    let mut text = String::new();
    let mut assets = Vec::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::String(s) => text.push_str(&s.text().replace("\r\n", "\n")),
            ClipboardEntry::Image(img) => {
                let ext = raster(&img.bytes)?;
                let name = format!("Screenshot.{ext}");
                let mime =
                    writer_ui::preview::asset_mime_for_path(std::path::Path::new(&name)).unwrap();
                let file = store
                    .stage_editor_asset(&img.bytes, mime, &name)
                    .map_err(|e| e.to_string())?;
                if !text.ends_with('\n') && (!text.is_empty() || needs_break) {
                    text.push('\n');
                }
                text.push_str(&format!("![Screenshot](asset://{}.{ext})\n", file.hash()));
                assets.push(file);
            }
            // A filename advertised alongside image bytes is not permission
            // to read additional paths or to embed the local path in a note.
            ClipboardEntry::ExternalPaths(_) => {}
        }
    }
    Ok(Import { text, assets })
}

impl WriterWorkspace {
    pub(super) fn importing_attachments(&self) -> bool {
        self.attachments.busy
    }
    pub(super) fn paste_images(
        &mut self,
        editor: Entity<EditorSession>,
        event: &PasteImages,
        cx: &mut Context<Self>,
    ) {
        if self.attachments.busy || self.attachment_modal() || self.waiting_for_save {
            return;
        }
        let Some(target) = Target::new(self, editor, cx) else {
            return;
        };
        let s = target.editor.read(cx);
        let start = target.selection.ordered_usize().start;
        if writer_core::parse_xl(&s.snapshot).blocks.iter().any(|b| {
            b.source_range.start <= start
                && start <= b.source_range.end
                && matches!(
                    b.kind,
                    writer_core::BlockKind::CodeBlock { .. }
                        | writer_core::BlockKind::RawSourceBlock
                )
        }) {
            self.status_banner = self
                .ui
                .text(
                    "Paste screenshots outside code blocks",
                    "请在代码块外粘贴截图",
                )
                .into();
            cx.notify();
            return;
        }
        let needs_break = start > 0 && !s.snapshot.text_string()[..start].ends_with('\n');
        self.attachments.busy = true;
        self.status_banner = self
            .ui
            .text("Importing screenshot…", "正在导入截图…")
            .into();
        let store = self.store.clone();
        let item = event.0.clone();
        let job = cx.background_spawn(async move { paste_payload(&store, &item, needs_break) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |ws, cx| {
                if ws.generation != target.generation {
                    return;
                }
                ws.attachments.busy = false;
                ws.status_banner = match result {
                    Ok(import) if ws.insert_import(&target, &import, cx) => String::new(),
                    Ok(_) => ws
                        .ui
                        .text(
                            "Note or selection changed. Paste again.",
                            "笔记或选区已变化，请重新粘贴。",
                        )
                        .into(),
                    Err(e) => e,
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn insert_import(&mut self, target: &Target, import: &Import, cx: &mut Context<Self>) -> bool {
        if !target.matches(self, cx) {
            return false;
        }
        let range = target.selection.ordered_range();
        let tx = EditTransaction::simple_text(
            &target.editor.read(cx).snapshot,
            writer_core::TextEdit::replace(range.start, range.end, &import.text),
            target.selection,
            Selection::caret(ByteOffset(range.start.0 + import.text.len())),
            false,
            "paste image",
        );
        self.commit_import(target, import, tx, cx)
    }

    fn commit_import(
        &mut self,
        target: &Target,
        import: &Import,
        tx: EditTransaction,
        cx: &mut Context<Self>,
    ) -> bool {
        if !target.matches(self, cx) {
            return false;
        }
        if !writer_core::transaction::apply_transaction(&target.editor.read(cx).snapshot, &tx)
            .is_ok_and(|(next, _)| PendingAsset::all_referenced(&next, &import.assets))
        {
            return false;
        }
        let id = tx.id.clone();
        let changed = target.editor.update(cx, |s, cx| {
            let changed = s.commit_transaction(tx);
            if changed {
                // These bytes were explicitly imported for this edit and
                // have a staging lease until the writer sends its receipt.
                if !import.assets.is_empty() {
                    std::sync::Arc::make_mut(&mut s.snapshot.bound_assets)
                        .extend(import.assets.iter().map(|a| a.hash().to_owned()));
                }
                cx.notify();
            }
            changed
        });
        if changed {
            if !import.assets.is_empty() {
                self.attachments.pending.insert(id, import.assets.clone());
            }
            self.observe_edits(target.editor.clone(), cx);
        }
        changed
    }
}
