//! Freeze the visible command target before rendering. A Save writes the
//! preview bytes, never a second query or a re-run of an external converter.
use super::*;
use gpui_kit::{AnyElement, Image, ImageFormat, Role, img};
use writer_io::{
    ExportIr,
    publish::{atomic_write_with_cancel, pdf_spread, render_artifact},
};

const FORMATS: [ExportFormatKind; 7] = [
    ExportFormatKind::Markdown,
    ExportFormatKind::PlainText,
    ExportFormatKind::Html,
    ExportFormatKind::Rtf,
    ExportFormatKind::Epub3,
    ExportFormatKind::Pdf,
    ExportFormatKind::Docx,
];

struct Sources {
    sheets: Vec<SheetSnapshot>,
    requested: Vec<SheetId>,
    chains: Vec<Vec<SheetId>>,
    hidden: Vec<SheetId>,
}

impl Sources {
    fn load(
        repo: &LibraryRepository,
        requested: Vec<SheetId>,
        visible: Option<HashSet<SheetId>>,
    ) -> Result<Self, String> {
        if requested.is_empty() {
            return Err("Select at least one visible sheet".into());
        }
        let chains = repo.list_all_glued_chains().map_err(|e| e.to_string())?;
        let mut ids = vec![];
        let mut seen = HashSet::new();
        let mut hidden = vec![];
        let mut allowed = vec![];
        let by_id: HashMap<_, _> = chains
            .iter()
            .enumerate()
            .flat_map(|(i, chain)| chain.iter().map(move |id| (id, i)))
            .collect();
        let mut used = HashSet::new();
        for id in &requested {
            if let Some(idx) = by_id.get(id) {
                if !used.insert(*idx) {
                    continue;
                }
                let mut chain = vec![];
                for member in &chains[*idx] {
                    if visible.as_ref().is_some_and(|v| !v.contains(member)) {
                        hidden.push(member.clone());
                        continue;
                    }
                    if seen.insert(member.clone()) {
                        ids.push(member.clone());
                    }
                    chain.push(member.clone());
                }
                allowed.push(chain);
            } else if seen.insert(id.clone()) {
                ids.push(id.clone());
            }
        }
        let sheets = repo.load_for_export(&ids).map_err(|e| e.to_string())?;
        Ok(Self {
            sheets,
            requested,
            chains: allowed,
            hidden,
        })
    }

    fn render(&self, format: ExportFormatKind, style: &ExportStyleIr) -> Result<ExportIr, String> {
        let scope = if self.requested.len() == 1 {
            ExportScope::SingleSheet
        } else {
            ExportScope::Collection
        };
        let plan = build_export_plan(
            &self.requested,
            &self.sheets,
            &self.chains,
            scope,
            format.label(),
            &style.id,
        );
        if plan.excluded.iter().any(|s| s.reason != "material") {
            return Err("Export range is no longer available".into());
        }
        if plan.included_ids.is_empty() {
            return Err(
                "All selected sheets are material. Select a single sheet to include it.".into(),
            );
        }
        let mut ir = render_export_ir(plan, &self.sheets, style.mode.into());
        if !self.hidden.is_empty() {
            ir.warnings.push(format!(
                "{} filtered members of a glued chain excluded. Clear the filter to include them.",
                self.hidden.len()
            ));
        }
        if !ir.plan.excluded.is_empty() {
            ir.warnings.push(format!(
                "{} material sheets excluded",
                ir.plan.excluded.len()
            ));
        }
        if ExportMode::from(style.mode) == ExportMode::Revision {
            ir.warnings
                .push("Revision includes comments and deleted text".into());
        }
        Ok(ir)
    }
}

pub(super) fn export_cli(repo: &LibraryRepository, id: SheetId) -> Result<String, String> {
    let sources = Sources::load(repo, vec![id], None)?;
    let ir = sources.render(ExportFormatKind::Markdown, &ExportStyleIr::manuscript())?;
    for warning in ir.warnings {
        eprintln!("Export · {warning}");
    }
    Ok(ir.markdown)
}

#[derive(Default)]
pub(super) struct Delivery {
    sources: Option<Arc<Sources>>,
    artifact: Option<Arc<Artifact>>,
    cancel_flag: Option<Arc<AtomicBool>>,
    pages_flag: Option<Arc<AtomicBool>>,
    serial: u64,
    restored: bool,
    applied_source: String,
    rendering: bool,
    saving: bool,
    saved: Option<PathBuf>,
    status: String,
    style_warnings: Vec<String>,
    show_source: bool,
    fragment: bool,
    folder: Option<PathBuf>,
    page: usize,
    pages: usize,
    spread: bool,
    zoom: f32,
    images: Vec<Arc<Image>>,
    image_warning: Option<String>,
    show_range: bool,
}

impl Delivery {
    fn stop_rendering(&mut self) {
        if let Some(flag) = self.cancel_flag.take() {
            flag.store(true, Ordering::Release);
        }
        if let Some(flag) = self.pages_flag.take() {
            flag.store(true, Ordering::Release);
        }
        self.rendering = false;
        self.saving = false;
        self.serial += 1;
        self.images.clear();
        self.image_warning = None;
        self.pages = 0;
        self.page = 1;
    }
    pub(super) fn cancel(&mut self) {
        self.stop_rendering();
        self.sources = None;
        self.artifact = None;
        self.saved = None;
        self.status.clear();
    }
    fn valid(&self, serial: u64) -> bool {
        self.serial == serial
            && self
                .cancel_flag
                .as_ref()
                .is_some_and(|f| !f.load(Ordering::Acquire))
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        self.stop_rendering();
    }
}

struct Artifact {
    bytes: Vec<u8>,
    title: String,
    labels: Vec<String>,
    ir: ExportIr,
    format: ExportFormatKind,

    destination: PathBuf,
}

fn render_job(
    sources: &Sources,
    format: ExportFormatKind,
    style: &ExportStyleIr,
    folder: PathBuf,
    fragment: bool,
    flag: &AtomicBool,
) -> Result<Artifact, String> {
    let mut ir = sources.render(format, style)?;
    let included: HashSet<_> = ir.plan.included_ids.iter().collect();
    let labels: Vec<_> = sources
        .sheets
        .iter()
        .filter(|s| included.contains(&s.id))
        .map(|s| {
            let title = s
                .text_string()
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("Untitled")
                .trim_start_matches('#')
                .trim()
                .chars()
                .take(52)
                .collect::<String>();
            format!("{title} · v{}", s.rev.0)
        })
        .collect();
    // Derive the title from the sanitized text, never from unfiltered source.
    let title = ir
        .plain_text
        .lines()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("Sanxiu Export")
        .chars()
        .take(80)
        .collect::<String>();
    let bytes = match format {
        ExportFormatKind::Markdown => ir.markdown.as_bytes().to_vec(),
        ExportFormatKind::PlainText => ir.plain_text.as_bytes().to_vec(),
        ExportFormatKind::Html => render_html_with_style(&ir, !fragment, &title, style)
            .content
            .into_bytes(),
        ExportFormatKind::Rtf => {
            let rtf = render_rtf(&ir, &sources.sheets);
            ir.warnings = rtf.warnings;
            rtf.content.into_bytes()
        }
        ExportFormatKind::Epub3 => render_artifact("epub", |p| {
            write_epub3(p, &title, "", &ir, style, Some(flag))
        })
        .map_err(|e| e.to_string())?,
        ExportFormatKind::Pdf => render_artifact("pdf", |p| {
            export_via_typst_pdf(p, "", &ir, style, Some(flag))
        })
        .map_err(|e| e.to_string())?,
        ExportFormatKind::Docx => render_artifact("docx", |p| {
            export_via_pandoc_docx_with_style(p, &ir, style, Some(flag))
        })
        .map_err(|e| e.to_string())?,
    };
    if bytes.is_empty() {
        return Err("This export is empty. Check the selected sheets and visibility mode.".into());
    }
    let filename = format!(
        "sanxiu-export-{}-{}.{}",
        now_secs(),
        &uuid::Uuid::new_v4().simple().to_string()[..6],
        format.ext()
    );
    let destination = folder.join(&filename);
    Ok(Artifact {
        bytes,
        title,
        labels,
        ir,
        format,
        destination,
    })
}

impl WriterWorkspace {
    /// Translate the UI at the presentation boundary. Keep CLI diagnostics,
    /// user-supplied names, output and converter details unchanged.
    fn export_message(&self, message: &str) -> String {
        if !self.ui.chinese {
            return message.into();
        }
        let translated = match message {
            "Select at least one visible sheet" => "请至少选择一篇可见稿件。",
            "Export range is no longer available" => "导出范围已失效，请重新选择稿件。",
            "All selected sheets are material. Select a single sheet to include it." => {
                "所选稿件均为素材。要导出素材，请单独选择一篇。"
            }
            "This export is empty. Check the selected sheets and visibility mode." => {
                "导出内容为空，请检查所选稿件和可见性设置。"
            }
            "Cancelled" => "已取消",
            "Revision includes comments and deleted text" => "修订稿将包含批注和已删除的文字。",
            "Missing sheet in export snapshot" => "导出快照中缺少稿件。",
            "Nested content exceeds 48 levels. Deepest span omitted." => {
                "嵌套超过 48 层，已略去最深层内容。"
            }
            "Unresolved object anchor retained as source." => "未解析的对象锚点已按源码保留。",
            "Image assets are not embedded. Captions are exported as text." => {
                "未嵌入图片。图注将以文字形式导出。"
            }
            "Video assets are not embedded. Safe video links are retained." => {
                "未嵌入视频。已保留安全的视频链接。"
            }
            "Complex LaTeX is kept as readable source in HTML, EPUB and PDF." => {
                "复杂的 LaTeX 公式在 HTML、EPUB 和 PDF 中将保留为源码。"
            }
            "Unlinked footnote or table marker retained as literal text." => {
                "未关联的脚注或表格标记将以纯文本保留。"
            }
            "Inline table inside formatting exported as text." => {
                "行内格式中的表格将以纯文本导出。"
            }
            "Markdown images retain references, not embedded files. Check paths before sharing." => {
                "Markdown 图片仅保留引用，未嵌入文件。分享前请检查路径。"
            }
            "Link destination omitted. Only HTTP(S), mail and anchors are linked." => {
                "已略去无法链接的地址。仅支持 HTTP(S)、邮件和锚点链接。"
            }
            _ => {
                if let Some(n) = message.strip_suffix(" filtered members of a glued chain excluded. Clear the filter to include them.") {
                    return format!("已排除同一拼接组中被筛选隐藏的 {n} 篇稿件。清除筛选即可包含这些稿件。");
                }
                if let Some(n) = message.strip_suffix(" material sheets excluded") {
                    return format!("已排除 {n} 篇素材稿件。");
                }
                if let Some(id) = message.strip_prefix("sheet ").and_then(|s| {
                    s.strip_suffix(": RTF table fidelity is degraded to plain paragraphs")
                }) {
                    return format!("稿件 {id} 中的表格将在 RTF 中转换为普通段落。");
                }
                if let Some(tool) = message
                    .strip_prefix("external converter '")
                    .and_then(|s| s.strip_suffix("' is not installed on this machine"))
                {
                    return format!("本机尚未安装导出所需的转换程序 {tool}。");
                }
                message
            }
        };
        translated.into()
    }

    fn export_style_warning(&self, warning: &str) -> String {
        if !self.ui.chinese {
            return warning.into();
        }
        let Some((position, detail)) = warning.split_once(" · ") else {
            return warning.into();
        };
        let description = match detail {
            "expected key and value" => "请填写属性名称和值".to_string(),
            "invalid selector" => "选择器无效".into(),
            "unmatched closing brace" => "多余的右花括号".into(),
            "unterminated string" => "字符串缺少结束引号".into(),
            _ => {
                if let Some(key) = detail
                    .strip_prefix("invalid ")
                    .and_then(|s| s.strip_suffix(" value"))
                {
                    format!("属性 {key} 的值无效")
                } else if let Some(key) = detail.strip_prefix("preserved unknown ULSS property ") {
                    format!("已保留未知的 ULSS 属性 {key}")
                } else if let Some(selector) = detail.strip_prefix("unclosed ") {
                    format!("{selector} 缺少右花括号")
                } else {
                    detail.into()
                }
            }
        };
        format!("{position} · {description}")
    }

    fn delivery_targets(&self) -> (Vec<SheetId>, Option<HashSet<SheetId>>) {
        if self.active_editor_pane == EditorPaneSide::Secondary {
            return (self.command_target().into_iter().collect(), None);
        }
        let visible = self.show_sheet_filter.then(|| {
            self.list
                .visible
                .iter()
                .filter_map(|&i| self.sheets.get(i).map(|s| s.id.clone()))
                .collect::<HashSet<_>>()
        });
        let ids = self
            .selected_sheets
            .iter()
            .filter(|id| visible.as_ref().is_none_or(|v| v.contains(id)))
            .cloned()
            .collect();
        (ids, visible)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(super) fn build_current_export_preview(&self) -> (ExportIr, String, Vec<String>) {
        let (ids, visible) = self.delivery_targets();
        let sources =
            Sources::load(&self.repo, ids, visible).expect("Test selection must be readable");
        let artifact = render_job(
            &sources,
            self.export_format,
            &self.current_export_style(),
            self.data_root.clone(),
            false,
            &AtomicBool::new(false),
        )
        .expect("Cannot generate preview");
        let text =
            String::from_utf8(artifact.bytes).unwrap_or_else(|_| artifact.ir.plain_text.clone());
        let warnings = artifact.ir.warnings.clone();
        (artifact.ir, text, warnings)
    }
    pub(super) fn remember_delivery(&mut self, _cx: &mut Context<Self>) {
        if self.store.is_read_only() || !self.delivery.restored {
            return;
        }
        let style = self.current_export_style();
        let source = if style.id == "custom-ulss" {
            &self.delivery.applied_source
        } else {
            ""
        };
        let format = match self.export_format {
            ExportFormatKind::Markdown => "markdown",
            f => f.ext(),
        };
        let mut prefs = self.prefs.clone();
        prefs.default_export_format = format.into();
        prefs.last_export_style = style.saved_style(source);
        if prefs == self.prefs {
            return;
        }
        match prefs.save_to_vault(&self.data_root) {
            Ok(_) => {
                self.applied_prefs = Some(prefs.clone());
                self.prefs = prefs;
            }
            Err(e) => {
                self.status_banner = format!(
                    "{} · {e}",
                    self.ui
                        .text("Could not save export settings", "保存导出设置失败")
                )
            }
        }
    }

    fn restore_delivery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.delivery.restored {
            return;
        }
        self.delivery.restored = true;
        let Some(raw) = self.prefs.last_export_style.as_deref() else {
            return;
        };
        let Some((style, source)) = ExportStyleIr::from_saved_style(raw) else {
            self.delivery.style_warnings.push(
                self.ui
                    .text(
                        "Unrecognized saved style. Using Manuscript.",
                        "无法识别已保存的样式，已使用手稿样式。",
                    )
                    .into(),
            );
            return;
        };
        let builtins = ExportStyleIr::builtins();
        self.export_style_idx = builtins
            .iter()
            .position(|s| s.id == style.id)
            .unwrap_or_default();
        self.custom_style_override = (builtins[self.export_style_idx] != style).then_some(style);
        if !source.is_empty() {
            self.delivery.style_warnings =
                parse_ulss("custom-ulss", "Custom ULSS", &source).warnings;
            self.delivery.applied_source = source.clone();
            self.custom_ulss_input
                .update(cx, |input, cx| input.set_value(source, window, cx));
        }
    }

    pub(super) fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.delivery.cancel();
        self.restore_delivery(window, cx);
        let hint = self.ui.text(
            "ULSS e.g. defaults { font-size: 11pt; line-height: 1.6; }",
            "ULSS 示例 defaults { font-size: 11pt; line-height: 1.6; }",
        );
        self.custom_ulss_input
            .update(cx, |input, cx| input.set_placeholder(hint, window, cx));
        self.delivery.zoom = 1.;
        self.delivery.show_range = false;
        self.delivery.show_source = false;
        self.export_show_ulss_editor = false;
        self.enter_overlay(OverlayMode::ExportDialog, window, cx);
        self.prepare_export(cx);
    }

    fn prepare_export(&mut self, cx: &mut Context<Self>) {
        if self.delivery.saving {
            return;
        }
        self.delivery.stop_rendering();
        self.delivery.artifact = None;
        self.delivery.saved = None;
        self.delivery.status.clear();
        self.delivery.rendering = true;
        let serial = self.delivery.serial;
        let generation = self.generation;
        let flag = Arc::new(AtomicBool::new(false));
        self.delivery.cancel_flag = Some(flag.clone());
        let style = self.current_export_style();
        let format = self.export_format;
        let sources = self.delivery.sources.clone();
        let (ids, visible) = self.delivery_targets();
        let repo = self.repo.clone();
        let folder = self
            .delivery
            .folder
            .clone()
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|h| h.join("Downloads"))
                    .filter(|p| p.is_dir())
            })
            .unwrap_or_else(|| self.data_root.join("exports"));
        let fragment = self.delivery.fragment;
        let task = cx.background_spawn(async move {
            let sources = match sources {
                Some(s) => s,
                None => Arc::new(Sources::load(&repo, ids, visible)?),
            };
            if flag.load(Ordering::Acquire) {
                return Err("Cancelled".to_owned());
            }
            let artifact = render_job(&sources, format, &style, folder, fragment, &flag);
            Ok((sources, artifact))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |ws, cx| {
                if generation != ws.generation
                    || !ws.delivery.valid(serial)
                    || ws.overlay != OverlayMode::ExportDialog
                {
                    return;
                }
                ws.delivery.rendering = false;
                match result {
                    Ok((sources, artifact)) => {
                        ws.delivery.sources = Some(sources);
                        match artifact {
                            Ok(artifact) => {
                                ws.delivery.artifact = Some(Arc::new(artifact));
                                if format == ExportFormatKind::Pdf {
                                    ws.delivery_pages(cx);
                                }
                            }
                            Err(e) => ws.delivery.status = ws.export_message(&e),
                        }
                    }
                    Err(e) => ws.delivery.status = ws.export_message(&e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn delivery_pages(&mut self, cx: &mut Context<Self>) {
        let Some(artifact) = self.delivery.artifact.clone() else {
            return;
        };
        if artifact.format != ExportFormatKind::Pdf {
            return;
        }
        let serial = self.delivery.serial;
        let generation = self.generation;
        let page = self.delivery.page;
        let spread = self.delivery.spread;
        let flag = Arc::new(AtomicBool::new(false));
        if let Some(old) = self.delivery.pages_flag.replace(flag.clone()) {
            old.store(true, Ordering::Release);
        }
        self.delivery.images.clear();
        let marker = flag.clone();
        let task =
            cx.background_spawn(async move { pdf_spread(&artifact.bytes, page, spread, &flag) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |ws, cx| {
                if generation != ws.generation
                    || !ws.delivery.valid(serial)
                    || marker.load(Ordering::Acquire)
                {
                    return;
                }
                match result {
                    Ok((count, pages)) => {
                        ws.delivery.pages = count;
                        ws.delivery.images = pages
                            .into_iter()
                            .map(|b| Arc::new(Image::from_bytes(ImageFormat::Png, b)))
                            .collect();
                    }
                    Err(e) => {
                        ws.delivery.image_warning = Some(format!(
                            "{} · {e}",
                            ws.ui.text("Page preview unavailable", "无法预览页面")
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn delivery_save_as(&mut self, cx: &mut Context<Self>) {
        let Some(artifact) = self.delivery.artifact.clone() else {
            return;
        };
        let generation = self.generation;
        let serial = self.delivery.serial;
        let folder = artifact.destination.parent().unwrap_or(&self.data_root);
        let path = cx.prompt_for_new_path(
            if folder.is_dir() {
                folder
            } else {
                &self.data_root
            },
            artifact.destination.file_name().and_then(|n| n.to_str()),
        );
        cx.spawn(async move |this, cx| {
            let picked = path.await;
            let _ = this.update(cx, |ws, cx| {
                if generation != ws.generation || !ws.delivery.valid(serial) {
                    return;
                }
                match picked {
                    Ok(Ok(Some(mut dest))) => {
                        if dest.extension().is_none() {
                            dest.set_extension(artifact.format.ext());
                        }
                        if dest
                            .extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|s| s.eq_ignore_ascii_case(artifact.format.ext()))
                        {
                            ws.write_delivery(dest, cx);
                        } else {
                            ws.delivery.status = if ws.ui.chinese {
                                format!("请使用 .{} 扩展名", artifact.format.ext())
                            } else {
                                format!("Choose a .{} filename", artifact.format.ext())
                            };
                        }
                    }
                    Ok(Ok(None)) => {
                        ws.delivery.status = ws.ui.text("Save cancelled", "已取消保存").into()
                    }
                    Ok(Err(err)) => {
                        ws.delivery.status = format!(
                            "{} · {err}",
                            ws.ui.text("File chooser failed", "无法打开文件选择器")
                        )
                    }
                    Err(_) => {
                        ws.delivery.status = ws
                            .ui
                            .text(
                                "File chooser unavailable · use Save",
                                "文件选择器不可用，请使用“保存”",
                            )
                            .into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn save_export_to_disk(&mut self, cx: &mut Context<Self>) {
        if let Some(artifact) = self.delivery.artifact.as_ref() {
            if self.delivery.saved.is_some() {
                return;
            }
            self.write_delivery(artifact.destination.clone(), cx);
        }
    }

    fn write_delivery(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(artifact) = self.delivery.artifact.clone() else {
            return;
        };
        let Some(flag) = self.delivery.cancel_flag.clone() else {
            return;
        };
        if self.delivery.rendering || self.delivery.saving {
            return;
        }
        let generation = self.generation;
        let serial = self.delivery.serial;
        self.delivery.saving = true;
        self.delivery.status = self.ui.text("Saving…", "正在保存…").into();
        let task = cx.background_spawn(async move {
            atomic_write_with_cancel(&path, &artifact.bytes, Some(&flag)).map(|_| path)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |ws, cx| {
                if generation != ws.generation || !ws.delivery.valid(serial) {
                    return;
                }
                ws.delivery.saving = false;
                ws.delivery.status = match result {
                    Ok(path) => {
                        ws.delivery.folder = path.parent().map(PathBuf::from);
                        ws.delivery.saved = Some(path.clone());
                        format!("{} · {}", ws.ui.text("Saved", "已保存"), path.display())
                    }
                    Err(e) => format!(
                        "{} · {e} · {}",
                        ws.ui.text("Save failed", "保存失败"),
                        ws.ui.text("choose Save As", "请使用“另存为”")
                    ),
                };
                ws.status_banner = ws.delivery.status.clone();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn apply_delivery_style(&mut self, cx: &mut Context<Self>) {
        if self.delivery.saving {
            return;
        }
        let source = self.custom_ulss_input.read(cx).value().to_string();
        self.delivery.style_warnings = parse_ulss("custom-ulss", "Custom ULSS", &source).warnings;
        self.delivery.applied_source = source;
        self.apply_custom_ulss(cx);
        self.prepare_export(cx);
    }

    pub(super) fn delivery_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay != OverlayMode::ExportDialog
            || self
                .custom_ulss_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self.delivery.saving
        {
            return false;
        }
        match key {
            "left" | "right" => {
                let n = FORMATS.len();
                let cur = FORMATS
                    .iter()
                    .position(|f| *f == self.export_format)
                    .unwrap_or(0);
                self.delivery.show_source = false;
                self.export_format = FORMATS[(cur + if key == "left" { n - 1 } else { 1 }) % n];
                self.prepare_export(cx);
            }
            "up" | "down" if self.delivery.pages > 0 => {
                let delta = if self.delivery.spread { 2 } else { 1 };
                self.delivery.page = if key == "up" {
                    self.delivery.page.saturating_sub(delta).max(1)
                } else {
                    (self.delivery.page + delta).min(self.delivery.pages)
                };
                self.delivery_pages(cx);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn render_export_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme();
        let tr = |en: &'static str, zh: &'static str| self.ui.text(en, zh);
        let width = (f32::from(window.viewport_size().width) - 32.).clamp(250., 880.);
        let height = (f32::from(window.viewport_size().height) - 32.).clamp(240., 760.);
        let compact = width < 660. || height < 510.;
        let padding = if compact { 10. } else { 16. };
        let w = width - 2. * padding - 4.;
        let style = self.current_export_style();
        // Only translate the display name. Preserve the style ID and source
        // so saved preferences and export bytes are locale independent.
        let base_name = style.name.trim_end_matches(" (Custom)");
        let style_name = match base_name {
            "Manuscript" => tr("Manuscript", "手稿"),
            "Book" => tr("Book", "书籍"),
            "Revision" => tr("Revision", "修订稿"),
            "Custom ULSS" => tr("Custom ULSS", "自定义 ULSS"),
            other => other,
        };
        let style_suffix = if style.name != base_name {
            tr(" (Custom)", "（自定义）")
        } else {
            ""
        };
        let button =
            |id: &'static str,
             label: String,
             active: bool,
             enabled: bool,
             action: fn(&mut WriterWorkspace, &mut Window, &mut Context<WriterWorkspace>),
             cx: &mut Context<Self>| {
                let accessible_name = match id {
                    "prev" => tr("Previous page", "上一页").into(),
                    "next" => tr("Next page", "下一页").into(),
                    "zoom-out" => tr("Zoom out", "缩小预览").into(),
                    "zoom-in" => tr("Zoom in", "放大预览").into(),
                    "delivery-smaller" => tr("Decrease export font size", "减小导出字号").into(),
                    "delivery-larger" => tr("Increase export font size", "增大导出字号").into(),
                    "delivery-ulss" => tr("Edit ULSS style", "编辑 ULSS 样式").into(),
                    "delivery-style" => format!(
                        "{} · {style_name}{style_suffix}",
                        tr("Change style", "切换导出样式")
                    ),
                    "delivery-size" => format!(
                        "{} · {}",
                        tr("Change paper size", "切换纸张大小"),
                        label.trim_end_matches("  ›")
                    ),
                    "delivery-targets" => format!(
                        "{} · {}",
                        tr("Show export range", "查看导出范围"),
                        label.trim_end_matches("  ›")
                    ),
                    "delivery-close" => label.trim_end_matches("  Esc").to_string(),
                    "delivery-save" => tr("Save", "保存").into(),
                    _ => label.clone(),
                };
                let shortcut = match id {
                    "prev" => Some("ArrowUp"),
                    "next" => Some("ArrowDown"),
                    "delivery-close" => Some("Escape"),
                    "delivery-save" if !self.export_show_ulss_editor => Some("Enter"),
                    "delivery-apply" => Some("Enter"),
                    _ => None,
                };
                div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(accessible_name)
                    .when_some(shortcut.filter(|_| enabled), |e, key| {
                        e.aria_keyshortcuts(key)
                    })
                    .when(matches!(id, "delivery-targets" | "delivery-ulss"), |e| {
                        e.aria_expanded(active)
                    })
                    .when(matches!(id, "spread" | "src"), |e| e.aria_selected(active))
                    .px(px(if compact { 7. } else { 9. }))
                    .py(px(if compact { 4. } else { 5. }))
                    .text_xs()
                    .rounded(px(6.))
                    .when(enabled, |el| {
                        el.cursor_pointer().hover(move |h| {
                            h.bg(theme.bg_button_hover).text_color(theme.fg_primary)
                        })
                    })
                    .bg(if active {
                        theme.active_selection_bg
                    } else {
                        theme.bg_button
                    })
                    .text_color(if active {
                        theme.active_selection_fg
                    } else {
                        theme.fg_primary
                    })
                    .when(!enabled, |el| {
                        el.aria_description(tr("Unavailable", "不可用"))
                            .opacity(if self.ui.contrast { 0.80 } else { 0.46 })
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |ws, _, window, cx| {
                            cx.stop_propagation();
                            if enabled {
                                action(ws, window, cx);
                            }
                        }),
                    )
                    .child(label)
            };
        let row = || {
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(5.))
                .w_full()
                .flex_shrink_0()
        };
        let busy = self.delivery.saving;
        let mut formats = row()
            .id("delivery-formats")
            .role(Role::Group)
            .aria_label(tr("Export format", "导出格式"))
            .aria_description(tr(
                "Use Left and Right to switch formats",
                "按左右方向键切换格式",
            ));
        for (i, format) in FORMATS.iter().copied().enumerate() {
            let active = self.export_format == format;
            let label = if format == ExportFormatKind::PlainText {
                tr("Plain Text", "纯文本")
            } else {
                format.label()
            };
            formats = formats.child(
                div()
                    .id(("format", i))
                    .role(Role::Button)
                    .aria_label(label)
                    .aria_selected(active)
                    .px(px(if compact { 6. } else { 10. }))
                    .py(px(if compact { 4. } else { 6. }))
                    .text_xs()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(if active {
                        theme.active_selection_bg
                    } else {
                        theme.bg_button
                    })
                    .text_color(if active {
                        theme.active_selection_fg
                    } else {
                        theme.fg_primary
                    })
                    .hover(move |h| h.bg(theme.bg_button_hover).text_color(theme.fg_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            if !s.delivery.saving && s.export_format != format {
                                s.export_format = format;
                                s.delivery.show_source = false;
                                s.prepare_export(cx);
                            }
                        }),
                    )
                    .child(label),
            );
        }
        let mut options = row().child(button(
            "delivery-style",
            format!("{style_name}{style_suffix}  ›"),
            false,
            !busy,
            |s, _, cx| {
                s.export_style_idx = (s.export_style_idx + 1) % ExportStyleIr::builtins().len();
                s.custom_style_override = None;
                s.delivery.style_warnings.clear();
                s.prepare_export(cx);
            },
            cx,
        ));
        if matches!(
            self.export_format,
            ExportFormatKind::Pdf | ExportFormatKind::Docx
        ) {
            let size = match style.page_size {
                PageSize::A4 => "A4",
                PageSize::Letter => tr("Letter", "美式信纸"),
                PageSize::Trade6x9 => tr("6 × 9 in", "6 × 9 英寸"),
            };
            options = options.child(button(
                "delivery-size",
                format!("{size}  ›"),
                false,
                !busy,
                |s, _, cx| {
                    s.cycle_custom_page_size(cx);
                    s.prepare_export(cx);
                },
                cx,
            ));
        }
        if matches!(
            self.export_format,
            ExportFormatKind::Pdf
                | ExportFormatKind::Docx
                | ExportFormatKind::Epub3
                | ExportFormatKind::Html
        ) {
            options = options
                .child(button(
                    "delivery-smaller",
                    "A−".into(),
                    false,
                    !busy,
                    |s, _, cx| {
                        s.adjust_custom_export_font(-0.5, cx);
                        s.prepare_export(cx);
                    },
                    cx,
                ))
                .child(format!(
                    "{} pt  ·  {}×",
                    style.font_size_pt, style.line_height
                ))
                .child(button(
                    "delivery-larger",
                    "A+".into(),
                    false,
                    !busy,
                    |s, _, cx| {
                        s.adjust_custom_export_font(0.5, cx);
                        s.prepare_export(cx);
                    },
                    cx,
                ))
                .child(button(
                    "delivery-ulss",
                    "ULSS".into(),
                    self.export_show_ulss_editor,
                    !busy,
                    |s, w, cx| {
                        s.export_show_ulss_editor = !s.export_show_ulss_editor;
                        let focus = if s.export_show_ulss_editor {
                            s.custom_ulss_input.read(cx).focus_handle(cx)
                        } else {
                            s.shell_focus.clone()
                        };
                        w.focus(&focus, cx);
                        cx.notify();
                    },
                    cx,
                ));
        }
        if self.export_format == ExportFormatKind::Html {
            options = options.child(button(
                "fragment",
                if self.delivery.fragment {
                    tr("Fragment", "片段")
                } else {
                    tr("Document", "完整文档")
                }
                .into(),
                false,
                !busy,
                |s, _, cx| {
                    s.delivery.fragment = !s.delivery.fragment;
                    s.prepare_export(cx);
                },
                cx,
            ));
        }
        if matches!(
            self.export_format,
            ExportFormatKind::Html | ExportFormatKind::Rtf
        ) {
            options = options.child(button(
                "src",
                tr("Source", "源码").into(),
                self.delivery.show_source,
                true,
                |s, _, cx| {
                    s.delivery.show_source = !s.delivery.show_source;
                    cx.notify();
                },
                cx,
            ));
        }
        let mut panel = div()
            .id("delivery")
            .role(Role::Dialog)
            .aria_label(tr("Export", "导出"))
            .w(px(width))
            .h(px(height))
            .overflow_y_scroll()
            .p(px(padding))
            .bg(theme.bg_popover)
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border_popover)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(if compact { 5. } else { 9. }))
            .text_xs()
            .text_color(theme.fg_primary)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                row()
                    .justify_between()
                    .child(div().text_lg().child(tr("Export", "导出")))
                    .child(button(
                        "delivery-close",
                        if self.delivery.rendering || busy {
                            tr("Cancel", "取消")
                        } else {
                            tr("Close  Esc", "关闭  Esc")
                        }
                        .into(),
                        false,
                        true,
                        |s, w, cx| s.leave_overlay(w, cx),
                        cx,
                    )),
            )
            .child(formats)
            .child(options);
        if self.export_show_ulss_editor {
            panel = panel.child(
                row()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.custom_ulss_input)
                                .aria_label(tr("ULSS source", "ULSS 样式源码")),
                        ),
                    )
                    .child(button(
                        "delivery-apply",
                        tr("Apply", "应用").into(),
                        true,
                        !busy,
                        |s, _, cx| s.apply_delivery_style(cx),
                        cx,
                    )),
            );
        }
        let mut preview = div()
            .id("delivery-preview")
            .role(Role::Region)
            .aria_label(tr("Export preview", "导出预览"))
            .overflow_y_scroll()
            .flex_1()
            .min_h(px(48.))
            .w_full()
            .p(px(10.))
            .bg(theme.bg_code)
            .rounded(px(6.))
            .border_1()
            .border_color(theme.hairline);
        let mut footer = row().justify_end();
        let mut warnings = self
            .delivery
            .style_warnings
            .iter()
            .map(|warning| self.export_style_warning(warning))
            .collect::<Vec<_>>();
        if let Some(a) = &self.delivery.artifact {
            let n = a.labels.len();
            let mut info = row().child(button(
                "delivery-targets",
                if self.ui.chinese {
                    format!("{n} 篇  ›")
                } else {
                    format!("{n} sheet{}  ›", if n == 1 { "" } else { "s" })
                },
                self.delivery.show_range,
                true,
                |s, _, cx| {
                    s.delivery.show_range = !s.delivery.show_range;
                    cx.notify();
                },
                cx,
            ));
            if let (Some(first), Some(last)) = (a.labels.first(), a.labels.last()) {
                let summary = if n > 1 {
                    format!("{first}   →   {last}")
                } else {
                    first.clone()
                };
                info = info.child(div().flex_1().min_w_0().truncate().child(summary));
            }
            info = info.child(div().text_color(theme.fg_secondary).child(format!(
                "{} {}  ·  {} {}",
                a.ir.footnotes.len(),
                tr("notes", "条脚注"),
                a.bytes.len(),
                tr("bytes", "字节")
            )));
            panel = panel.child(info);
            warnings.extend(
                a.ir.warnings
                    .iter()
                    .map(|warning| self.export_message(warning)),
            );
            if let Some(warning) = &self.delivery.image_warning {
                warnings.push(warning.clone());
            }
            if self.delivery.show_range {
                for (i, item) in a.labels.iter().enumerate() {
                    preview = preview.child(div().text_sm().mb(px(6.)).child(format!(
                        "{}.  {}",
                        i + 1,
                        item
                    )));
                }
            } else if a.format == ExportFormatKind::Pdf && self.delivery.image_warning.is_none() {
                let page = self.delivery.page;
                let pages = self.delivery.pages;
                if pages > 0 {
                    panel = panel.child(
                        row()
                            .justify_center()
                            .child(button(
                                "prev",
                                "‹".into(),
                                false,
                                page > 1,
                                |s, w, cx| {
                                    s.delivery_key("up", w, cx);
                                },
                                cx,
                            ))
                            .child(format!("{page} / {pages}"))
                            .child(button(
                                "next",
                                "›".into(),
                                false,
                                page < pages,
                                |s, w, cx| {
                                    s.delivery_key("down", w, cx);
                                },
                                cx,
                            ))
                            .child(button(
                                "spread",
                                tr("Two pages", "双页").into(),
                                self.delivery.spread,
                                true,
                                |s, _, cx| {
                                    s.delivery.spread = !s.delivery.spread;
                                    s.delivery_pages(cx);
                                },
                                cx,
                            ))
                            .child(button(
                                "zoom-out",
                                "−".into(),
                                false,
                                true,
                                |s, _, cx| {
                                    s.delivery.zoom = (s.delivery.zoom - 0.2).max(0.5);
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(format!("{:.0}%", 100. * self.delivery.zoom))
                            .child(button(
                                "zoom-in",
                                "+".into(),
                                false,
                                true,
                                |s, _, cx| {
                                    s.delivery.zoom = (s.delivery.zoom + 0.2).min(2.);
                                    cx.notify();
                                },
                                cx,
                            )),
                    );
                }
                if self.delivery.images.is_empty() {
                    preview = preview.child(tr("Rendering page…", "正在生成页面…"));
                } else {
                    let image_width =
                        (w - 42.) * self.delivery.zoom / if self.delivery.spread { 2. } else { 1. };
                    let ratio = match style.page_size {
                        PageSize::A4 => 297. / 210.,
                        PageSize::Letter => 11. / 8.5,
                        PageSize::Trade6x9 => 1.5,
                    };
                    let mut paper = div().flex().items_start().gap(px(8.));
                    for image in &self.delivery.images {
                        paper = paper.child(
                            img(image.clone())
                                .w(px(image_width))
                                .h(px(image_width * ratio))
                                .flex_shrink_0()
                                .object_fit(gpui_kit::ObjectFit::Contain),
                        );
                    }
                    preview = preview.overflow_x_scroll().child(paper);
                }
            } else {
                let exact = matches!(
                    a.format,
                    ExportFormatKind::Markdown | ExportFormatKind::PlainText
                ) || self.delivery.show_source;
                if exact {
                    let raw = std::str::from_utf8(&a.bytes).unwrap_or(&a.ir.plain_text);
                    let shown = excerpt(raw, &mut 16000);
                    preview = preview.child(div().text_sm().child(shown.to_owned()));
                    if shown.len() < raw.len() {
                        preview = preview.child(tr(
                            "… Preview shortened. Full export preserved.",
                            "… 预览已截短，导出仍使用完整内容。",
                        ));
                    }
                } else {
                    preview = preview
                        .child(
                            div()
                                .text_color(theme.fg_secondary)
                                .mb(px(8.))
                                .child(format!(
                                    "{}  ·  {}  ·  {}",
                                    tr("Unpaginated preview", "内容预览（不分页）"),
                                    a.format.label(),
                                    a.title
                                )),
                        )
                        .child(formatted_preview(a, &style, theme, self.ui.chinese));
                }
            }
            if matches!(
                a.format,
                ExportFormatKind::Markdown
                    | ExportFormatKind::PlainText
                    | ExportFormatKind::Html
                    | ExportFormatKind::Rtf
            ) {
                footer = footer.child(button(
                    "delivery-copy",
                    tr("Copy text", "复制文本").into(),
                    false,
                    !busy,
                    |s, _, cx| {
                        if let Some(a) = &s.delivery.artifact
                            && let Ok(text) = std::str::from_utf8(&a.bytes)
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
                            s.delivery.status = s.ui.text("Copied text", "已复制文本").into();
                            cx.notify();
                        }
                    },
                    cx,
                ));
            }
            let ready = self.delivery.saved.is_none();
            if !ready {
                footer = footer
                    .child(button(
                        "delivery-reveal",
                        tr("Show file", "显示文件").into(),
                        false,
                        !busy,
                        |s, _, cx| {
                            if let Some(path) = &s.delivery.saved {
                                cx.reveal_path(path);
                            }
                        },
                        cx,
                    ))
                    .child(button(
                        "delivery-open",
                        tr("Open", "打开").into(),
                        true,
                        !busy,
                        |s, _, cx| {
                            if let Some(path) = &s.delivery.saved {
                                cx.open_with_system(path);
                            }
                        },
                        cx,
                    ));
            }
            footer = footer.child(button(
                "delivery-save-as",
                tr("Save As…", "另存为…").into(),
                false,
                !busy,
                |s, _, cx| s.delivery_save_as(cx),
                cx,
            ));
            if ready {
                footer = footer.child(button(
                    "delivery-save",
                    if self.export_show_ulss_editor {
                        tr("Save", "保存")
                    } else {
                        tr("Save  ↵", "保存  ↵")
                    }
                    .into(),
                    true,
                    !busy,
                    |s, _, cx| s.save_export_to_disk(cx),
                    cx,
                ));
            }
            let destination = self
                .delivery
                .saved
                .as_ref()
                .unwrap_or(&a.destination)
                .display()
                .to_string();
            panel = panel.child(preview).child(
                div()
                    .id("delivery-destination")
                    .role(Role::Group)
                    .aria_label(tr("Destination", "导出位置"))
                    .aria_description(destination.clone())
                    .w_full()
                    .flex_shrink_0()
                    .truncate()
                    .text_color(theme.fg_secondary)
                    .child(destination),
            );
        } else {
            panel = panel.child(preview.child(if self.delivery.rendering {
                tr("Preparing preview…", "正在生成预览…")
            } else {
                tr("Cannot prepare export", "未能生成预览")
            }));
            if !self.delivery.rendering {
                footer = footer.child(button(
                    "retry",
                    tr("Retry", "重试").into(),
                    false,
                    true,
                    |s, _, cx| s.prepare_export(cx),
                    cx,
                ));
            }
        }
        if !warnings.is_empty() || !self.delivery.status.is_empty() {
            if !self.delivery.status.is_empty() {
                warnings.push(self.delivery.status.clone());
            }
            let message = warnings.join("\n");
            panel = panel.child(
                div()
                    .id("delivery-warnings")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .overflow_y_scroll()
                    .max_h(px(if compact { 42. } else { 58. }))
                    .flex_shrink_0()
                    .w_full()
                    .text_color(theme.fg_secondary)
                    .child(message),
            );
        }
        panel.child(footer).into_any_element()
    }
}

/// Non-PDF previews share the actual output tree. The rich preview is
/// intentionally unpaginated and never reparses HTML or runs user markup.
fn formatted_preview(
    a: &Artifact,
    style: &ExportStyleIr,
    theme: WriterTheme,
    chinese: bool,
) -> AnyElement {
    use writer_io::document::{Block, Inline, Line};
    let font = style
        .font_family
        .split(',')
        .next()
        .unwrap_or("Serif")
        .trim()
        .trim_matches('"')
        .to_owned();
    let em = style.font_size_pt * 96. / 72.;
    let lead = em * style.line_height;
    let mut column = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(14.))
        .bg(theme.bg_editor)
        .text_color(theme.fg_primary)
        .font_family(font)
        .text_size(px(em))
        .line_height(px(lead));
    // Bound work on the foreground thread regardless of export size.
    let mut remaining = 16_000;
    let mut rows = 0usize;
    let parts = std::iter::once(a.ir.body()).chain(a.ir.note_bodies().iter().map(Vec::as_slice));
    'content: for (number, blocks) in parts.enumerate() {
        if number > 0 {
            column = column.child(
                div()
                    .pt(px(5.))
                    .border_t_1()
                    .border_color(theme.hairline)
                    .text_xs()
                    .text_color(theme.fg_secondary)
                    .child(format!("[{number}]")),
            );
        }
        for block in blocks {
            if remaining == 0 || rows >= 320 {
                remaining = 0;
                break 'content;
            }
            rows += 1;
            let line = div().w_full().flex_shrink_0();
            match block {
                Block::Line(kind, items) => {
                    if items.is_empty() {
                        continue;
                    }
                    let (line, prefix) = match kind {
                        Line::Heading(level) => {
                            let ratio = 1. + 0.16 * (6 - *level) as f32;
                            (
                                line.font_weight(gpui_kit::FontWeight::BOLD)
                                    .text_size(px(em * ratio))
                                    .line_height(px(lead * ratio)),
                                "",
                            )
                        }
                        Line::Paragraph => (line, ""),
                        Line::List(prefix) => (line, prefix.as_str()),
                    };
                    if let Some(n) = items.iter().find_map(Inline::equation_number) {
                        column = column.child(
                            line.flex()
                                .items_center()
                                .child(prefix.to_owned())
                                .child(div().flex_1().min_w_0().text_center().child(styled_text(
                                    items,
                                    "",
                                    theme,
                                    &mut remaining,
                                )))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme.fg_secondary)
                                        .child(format!("({n})")),
                                ),
                        );
                    } else {
                        column = column.child(line.child(styled_text(
                            items,
                            prefix,
                            theme,
                            &mut remaining,
                        )));
                    }
                }
                Block::Quote(paragraphs) => {
                    let mut quote = line
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .pl(px(em))
                        .border_l_2()
                        .border_color(theme.hairline);
                    for (i, items) in paragraphs.iter().enumerate() {
                        if remaining == 0 || (i > 0 && rows >= 320) {
                            remaining = 0;
                            break;
                        }
                        rows += usize::from(i > 0);
                        quote = quote.child(div().min_h(px(lead)).child(styled_text(
                            items,
                            "",
                            theme,
                            &mut remaining,
                        )));
                    }
                    column = column.child(quote);
                }
                Block::Divider => column = column.child(line.h(px(1.)).bg(theme.hairline)),
                Block::Table(table) => {
                    for (i, row) in table.iter().enumerate() {
                        if remaining == 0 || rows >= 320 {
                            remaining = 0;
                            break 'content;
                        }
                        rows += 1;
                        let mut row_el = div().flex().w_full().flex_shrink_0().when(i == 0, |el| {
                            el.bg(theme.bg_button)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        });
                        for cell in row.iter().take(40) {
                            row_el = row_el.child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .p(px(5.))
                                    .border_1()
                                    .border_color(theme.hairline)
                                    .child(styled_text(cell, "", theme, &mut remaining)),
                            );
                        }
                        column = column.child(row_el);
                        if row.len() > 40 {
                            remaining = 0;
                            break 'content;
                        }
                    }
                }
                Block::Contents(titles) => {
                    for title in titles {
                        if remaining == 0 || rows >= 320 {
                            remaining = 0;
                            break 'content;
                        }
                        rows += 1;
                        column = column.child(
                            div()
                                .pl(px(em))
                                .child(excerpt(title, &mut remaining).to_owned()),
                        );
                    }
                }
                Block::Code { prefix, text, .. } => {
                    let sample = excerpt(text, &mut remaining);
                    column = column.child(
                        line.font_family("monospace")
                            .p(px(7.))
                            .bg(theme.bg_code)
                            .child(writer_io::document::code_with_prefix(prefix, sample)),
                    )
                }
            }
        }
    }
    if remaining == 0 {
        column = column.child(
            div()
                .text_xs()
                .text_color(theme.fg_muted)
                .child(if chinese {
                    "… 预览已截短，导出仍使用完整内容。"
                } else {
                    "… Preview shortened. Full export preserved."
                }),
        );
    }
    column.into_any_element()
}

fn excerpt<'a>(text: &'a str, budget: &mut usize) -> &'a str {
    let n = text
        .char_indices()
        .nth(*budget)
        .map_or(text.len(), |(i, _)| i);
    let s = &text[..n];
    *budget = budget.saturating_sub(s.chars().count());
    s
}

fn styled_text(
    items: &[writer_io::document::Inline],
    prefix: &str,
    theme: WriterTheme,
    budget: &mut usize,
) -> gpui_kit::StyledText {
    use gpui_kit::HighlightStyle;
    use writer_io::document::{Inline, Style};
    fn spans(
        items: &[Inline],
        style: HighlightStyle,
        theme: WriterTheme,
        budget: &mut usize,
        text: &mut String,
        runs: &mut Vec<(std::ops::Range<usize>, HighlightStyle)>,
    ) {
        for item in items {
            if *budget == 0 {
                return;
            }
            let from = text.len();
            let mut attrs = style;
            match item {
                Inline::Text(s) => text.push_str(excerpt(s, budget)),
                Inline::Code(s) => {
                    attrs.background_color = Some(theme.bg_code);
                    text.push_str(excerpt(s, budget));
                }
                Inline::Math { latex, .. } => {
                    attrs.font_style = Some(gpui_kit::FontStyle::Italic);
                    let math = writer_ui::preview::render_latex_unicode(excerpt(latex, budget));
                    text.push_str(&math);
                }
                Inline::Note(n) => {
                    attrs.color = Some(theme.accent);
                    text.push_str(excerpt(&format!("[{n}]"), budget));
                }
                Inline::Style(style, children) => {
                    match style {
                        Style::Strong => attrs.font_weight = Some(gpui_kit::FontWeight::BOLD),
                        Style::Emphasis => attrs.font_style = Some(gpui_kit::FontStyle::Italic),
                        Style::Highlight | Style::Comment => {
                            attrs.background_color = Some(theme.bg_button_hover)
                        }
                        Style::Link(_) => attrs.color = Some(theme.accent),
                        Style::Deletion => attrs.strikethrough = Some(Default::default()),
                    }
                    spans(children, attrs, theme, budget, text, runs);
                    continue;
                }
            }
            if attrs != Default::default() && text.len() > from {
                runs.push((from..text.len(), attrs));
            }
        }
    }
    let mut text = excerpt(prefix, budget).to_owned();
    let mut runs = Vec::new();
    spans(
        items,
        Default::default(),
        theme,
        budget,
        &mut text,
        &mut runs,
    );
    gpui_kit::StyledText::new(text).with_highlights(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{interaction::setup, output::with_workspace};
    use gpui_kit::TestAppContext;
    use std::fs;

    #[gpui_kit::test]
    fn filtered_glue_never_reintroduces_hidden_members_or_cleared_selection(
        cx: &mut TestAppContext,
    ) {
        with_workspace(cx, |ws, _, _| {
            let left = SheetId("left".into());
            let right = SheetId("right".into());
            ws.store
                .glue_sheets(&[left.clone(), right.clone()])
                .unwrap();
            ws.selected_sheets = vec![left.clone(), right.clone()];
            ws.show_sheet_filter = true;
            ws.list.visible = vec![ws.sheets.iter().position(|r| r.id == right).unwrap()];
            let (ir, body, warnings) = ws.build_current_export_preview();
            assert_eq!(ir.plan.included_ids, vec![right]);
            assert!(body.contains("Right") && !body.contains("Left"));
            assert!(warnings.iter().any(|s| s.contains("filtered")));
            ws.selected_sheets.clear();
            let (requested, visible) = ws.delivery_targets();
            assert!(Sources::load(&ws.repo, requested, visible).is_err());
            assert!(export_cli(&ws.repo, SheetId("gone".into())).is_err());
            let text = export_cli(&ws.repo, left).unwrap();
            assert!(text.find("Left").unwrap() < text.find("Right").unwrap());
        });
    }

    #[gpui_kit::test]
    fn delivery_latest_preview_is_saved_exactly_and_restores_style(cx: &mut TestAppContext) {
        let (ws, v, _root) = setup(cx);
        let dir = v.update(|_, c| ws.read(c).data_root.join("files"));
        v.update(|w, c| {
            ws.update(c, |s, c| {
                s.delivery.folder = Some(dir.clone());
                s.open_export(w, c);
                let old = s.delivery.cancel_flag.clone().unwrap();
                s.export_format = ExportFormatKind::Html;
                s.custom_ulss_input.update(c, |i, c| {
                    i.set_value("defaults { font-size: 11pt; line-height: 1.6; }", w, c)
                });
                s.apply_delivery_style(c);
                assert!(old.load(Ordering::Acquire));
            });
        });
        v.run_until_parked();
        let (bytes, path) = v.update(|_, c| {
            ws.update(c, |s, c| {
                let output = s.delivery.artifact.as_ref().expect(&s.delivery.status);
                assert_eq!(output.format, ExportFormatKind::Html);
                let actual = String::from_utf8(output.bytes.clone()).unwrap();
                assert!(actual.contains("font-size: 11pt; line-height: 1.6;"));
                let saved = (output.bytes.clone(), output.destination.clone());
                s.save_export_to_disk(c);
                saved
            })
        });
        v.run_until_parked();
        assert!(path.starts_with(&dir));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        v.update(|w, c| {
            ws.update(c, |s, c| {
                assert_eq!(s.delivery.saved.as_ref(), Some(&path));
                s.leave_overlay(w, c);
                let prefs = WriterPreferences::try_load_from_vault(&s.data_root).unwrap();
                assert_eq!(prefs.default_export_format, "html");
                s.delivery = Default::default();
                s.custom_style_override = None;
                s.prefs = prefs;
                s.restore_delivery(w, c);
                assert_eq!(s.current_export_style().font_size_pt, 11.);
                assert!(s.custom_ulss_input.read(c).value().contains("11pt"));
            })
        });
    }

    #[gpui_kit::test]
    fn closing_export_invalidates_background_preview(cx: &mut TestAppContext) {
        let (ws, v, _root) = setup(cx);
        v.update(|w, c| {
            ws.update(c, |s, c| {
                s.open_export(w, c);
                let flag = s.delivery.cancel_flag.clone().unwrap();
                s.leave_overlay(w, c);
                assert!(flag.load(Ordering::Acquire));
            })
        });
        v.run_until_parked();
        v.update(|_, c| {
            let session = &ws.read(c).delivery;
            assert!(session.artifact.is_none() && !session.rendering && session.sources.is_none());
        });
    }
}
