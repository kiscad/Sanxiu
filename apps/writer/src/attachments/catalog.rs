use super::*;
use gpui_kit::{Div, Stateful};
use writer_store::assets::{AssetCleanup, AssetLocation, AssetRecord};
type Shell = Stateful<Div>;
const PAGE: usize = 40;

#[derive(Default)]
pub(super) struct Panel {
    request: uuid::Uuid,
    pub rows: Vec<AssetRecord>,
    pub preview: Option<Preview>,
    pub(super) message: String,
    loading: bool,
    ascending: bool,
    page: usize,
}

#[derive(Clone, Copy)]
pub(super) enum Cleanup {
    Unused,
    DotLottie,
}

// Keep the cleanup operation bound to the exact list the reader approved.
pub(super) struct Preview {
    kind: Cleanup,
    pub plan: AssetCleanup,
}

impl Preview {
    fn bytes(&self) -> u64 {
        self.plan.files.iter().map(|f| f.bytes).sum()
    }
}

pub(super) enum Job {
    List,
    Verify,
    Restore(String),
    Preview(Cleanup),
    Clean(uuid::Uuid),
}

fn size_text(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KiB", n as f64 / 1024.)
    } else {
        format!("{:.2} MiB", n as f64 / 1_048_576.)
    }
}
impl WriterWorkspace {
    pub(crate) fn open_asset_center(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) {
            return;
        }
        self.attachments.catalog = Some(Panel::default());
        self.asset_job(Job::List, cx);
    }
    pub(super) fn close_asset_center(&mut self, cx: &mut Context<Self>) {
        if self.attachments.busy {
            return;
        }
        if let Some(p) = &mut self.attachments.catalog
            && p.preview.take().is_some()
        {
            p.message.clear();
        } else {
            self.attachments.catalog = None;
        }
        cx.notify();
    }

    pub(super) fn asset_job(&mut self, job: Job, cx: &mut Context<Self>) {
        let Some(p) = &mut self.attachments.catalog else {
            return;
        };
        if p.loading {
            return;
        }
        if let Job::Clean(id) = &job
            && (*id != p.request || p.preview.is_none() || self.store.is_read_only())
        {
            return;
        }
        self.attachments.busy = matches!(job, Job::Clean(_) | Job::Restore(_));
        let request = uuid::Uuid::new_v4();
        p.request = request;
        p.loading = true;
        p.message = if matches!(job, Job::Preview(Cleanup::DotLottie)) {
            self.ui
                .text("Checking old animation previews…", "正在核验旧动图预览…")
        } else {
            self.ui.text("Working…", "正在处理…")
        }
        .into();
        let approved = p.preview.take();
        let store = self.store.clone();
        let chinese = self.ui.chinese;
        let task = cx.background_spawn(async move {
            let mut message = String::new();
            let mut verify = false;
            match job {
                Job::List => {}
                Job::Verify => {
                    verify = true;
                }
                Job::Restore(_hash) => {
                    message = "Already verified · 文件完好".into();
                    verify = true;
                }
                Job::Preview(kind) => {
                    let plan = match kind {
                        Cleanup::Unused => store.preview_asset_cleanup()?,
                        Cleanup::DotLottie => crate::dotlottie_cleanup::preview(&store)?,
                    };
                    return Ok((None, Some(Preview { kind, plan }), message));
                }
                Job::Clean(_) => {
                    let preview = approved.expect("preview checked above");
                    match preview.kind {
                        Cleanup::Unused => {
                            let count = store.apply_asset_cleanup(&preview.plan)?;
                            message = format!("Removed · 已清理 {count}");
                        }
                        Cleanup::DotLottie => {
                            let count = crate::dotlottie_cleanup::apply(&store, &preview.plan)?;
                            let size = size_text(preview.bytes());
                            message = if chinese {
                                format!("已清理 {count} 个旧动图预览文件，共 {size}。原始附件已保留。")
                            } else {
                                format!("Removed {count} old animation preview files ({size}). Original attachments kept.")
                            };
                            // The attachment inventory and verification results are unchanged.
                            return Ok((None, None, message));
                        }
                    }
                }
            }
            let rows = store.asset_inventory(verify)?;
            if verify && message.is_empty() {
                let n = rows.iter().filter(|r| r.verified == Some(false)).count();
                message = format!("Missing or damaged · 缺失或损坏 {n}");
            }
            Ok::<_, writer_store::schema::StoreError>((Some(rows), None, message))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                let Some(p) = s
                    .attachments
                    .catalog
                    .as_mut()
                    .filter(|p| p.request == request)
                else {
                    return;
                };
                s.attachments.busy = false;
                p.loading = false;
                match result {
                    Ok((rows, preview, message)) => {
                        if let Some(mut rows) = rows {
                            if p.ascending {
                                rows.reverse();
                            }
                            p.page = p.page.min(rows.len().saturating_sub(1) / PAGE);
                            p.rows = rows;
                        }
                        p.message = message;
                        p.preview = preview;
                    }
                    Err(e) => {
                        p.message = e.to_string();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn locate_attachment(
        &mut self,
        location: &AssetLocation,
        hash: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = location.sheet.clone() else {
            return;
        };
        self.attachments.catalog = None;
        if location.trash {
            self.select_library_view(LibraryFilterView::Trash, cx);
            self.selected_sheets = vec![sheet.clone()];
            self.list.anchor = Some(sheet.clone());
            self.list.lead = Some(sheet);
            self.show_pane(Pane::Sheets, false, w, cx);
            self.reveal_selection();
        } else {
            self.open_sheet(sheet.clone(), cx);
            if self.active_sheet_id == Some(sheet) {
                if !location.history {
                    self.editor_session.update(cx,|s,cx|{
                        let src=s.snapshot.text_string();
                        let at=src.find(&format!("asset://{hash}")).or_else(||s.snapshot.objects.iter().find(|o|matches!(&o.kind,ObjectKind::Image{asset:Some(a),..} if a.0==hash)).map(|o|o.start.0));
                        if let Some(at)=at {s.set_selection(Selection::caret(ByteOffset(at)));cx.notify();}
                    });
                    self.focus_editor(w, cx);
                }
            }
        }
        cx.notify();
    }

    fn catalog_row(
        &self,
        record: &AssetRecord,
        i: usize,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = |en, zh| self.ui.text(en, zh);
        let theme = self.theme();
        let status = match record.verified {
            None => "",
            Some(true) => " · ✓",
            Some(false) => t(" · Missing or damaged", " · 缺失或损坏"),
        };
        let mut item = div()
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .border_b_1()
            .border_color(theme.hairline)
            .child(format!(
                "{} · {}{status}",
                record.name,
                size_text(record.bytes)
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(theme.fg_secondary)
                    .child(format!("{}  ·  {}", record.mime, &record.hash[..12])),
            );
        if record.locations.is_empty() {
            item = item.child(t("No references", "无引用"));
        }
        for (j, location) in record.locations.iter().enumerate() {
            let category = if location.trash {
                t("Trash", "废纸篓")
            } else if location.history {
                t("History", "历史版本")
            } else {
                t("Current", "当前")
            };
            let mut line = div().flex().items_center().gap(px(6.)).text_xs().child(
                div()
                    .flex_1()
                    .child(format!("{category} · {}", location.title)),
            );
            if enabled && location.sheet.is_some() {
                let location = location.clone();
                let hash = record.hash.clone();
                line = line.child(
                    self.file_button(t("Locate", "定位"), false)
                        .id(gpui_kit::ElementId::Name(
                            format!("asset-locate-{i}-{j}").into(),
                        ))
                        .debug_selector(move || format!("asset-locate-{i}-{j}"))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.locate_attachment(&location, &hash, w, cx)
                        })),
                );
            }
            item = item.child(line);
        }
        if enabled
            && !self.store.is_read_only()
            && record.verified == Some(false)
            && !record.locations.is_empty()
        {
            let hash = record.hash.clone();
            item = item.child(
                self.file_button(t("Recover from backup", "从备份补回"), true)
                    .id(("asset-repair", i))
                    .debug_selector(move || format!("asset-repair-{i}"))
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.asset_job(Job::Restore(hash.clone()), cx)),
                    ),
            );
        }
        item
    }

    pub(super) fn render_asset_center(
        &self,
        root: Shell,
        p: &Panel,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Shell {
        let t = |en, zh| self.ui.text(en, zh);
        let mut controls = div().flex().items_center().flex_wrap().gap(px(6.));
        let mut list = div()
            .id("assets-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .text_sm();
        let summary;
        if let Some(preview) = &p.preview {
            let plan = &preview.plan;
            let size = size_text(preview.bytes());
            let (notice, confirm, button_id) = match preview.kind {
                Cleanup::Unused => {
                    summary = format!(
                        "{} · {} · {size} · {} {}",
                        t("Unreferenced files", "未引用文件"),
                        plan.files.len(),
                        t("Metadata", "元数据"),
                        plan.metadata.len()
                    );
                    (
                        t(
                            "Only these unused files and records will be permanently removed. Referenced files and backups are kept.",
                            "仅永久移除以下未使用的文件和记录。保留所有被引用文件及备份。",
                        ),
                        t("Permanently remove listed items", "永久移除清单中的项目"),
                        "assets-clean",
                    )
                }
                Cleanup::DotLottie => {
                    summary = format!(
                        "{} · {} · {size}",
                        t("Verified animation preview files", "已核验的旧动图预览文件"),
                        plan.files.len()
                    );
                    let notice = if plan.files.is_empty() {
                        t(
                            "No old animation previews could be verified for removal.",
                            "没有找到可安全清理的旧动图预览。",
                        )
                    } else {
                        t(
                            "Only the listed preview files will be permanently removed. Original .lottie attachments, notes and backups are kept.",
                            "仅永久删除下列旧预览文件。原始 .lottie 附件、笔记和备份都会保留。",
                        )
                    };
                    (
                        notice,
                        t("Delete old previews", "确认删除旧预览"),
                        "assets-dotlottie-clean",
                    )
                }
            };
            list = list.child(div().py(px(8.)).child(notice));
            list = list.children(plan.files.iter().map(|f| {
                div().py(px(3.)).child(format!(
                    "{} · {}",
                    f.path.file_name().unwrap_or_default().to_string_lossy(),
                    size_text(f.bytes)
                ))
            }));
            list = list.children(plan.metadata.iter().map(|hash| {
                div()
                    .py(px(3.))
                    .child(format!("{} · {hash}", t("Metadata", "元数据")))
            }));
            if !self.store.is_read_only() && (!plan.files.is_empty() || !plan.metadata.is_empty()) {
                let request = p.request;
                controls = controls.child(
                    self.file_button(confirm, true)
                        .id(button_id)
                        .debug_selector(move || button_id.into())
                        .on_click(
                            cx.listener(move |s, _, _, cx| s.asset_job(Job::Clean(request), cx)),
                        ),
                );
            }
        } else {
            let mut sizes = [0u64; 3];
            for record in &p.rows {
                let bucket = if record.locations.iter().any(|l| !l.trash && !l.history) {
                    0
                } else if record.locations.iter().any(|l| l.trash) {
                    1
                } else if !record.locations.is_empty() {
                    2
                } else {
                    continue;
                };
                sizes[bucket] = sizes[bucket].saturating_add(record.bytes);
            }
            summary = format!(
                "{} {}  ·  {} {}  ·  {} {}",
                t("Current", "当前"),
                size_text(sizes[0]),
                t("Trash", "废纸篓"),
                size_text(sizes[1]),
                t("History only", "仅历史"),
                size_text(sizes[2])
            );
            let pages = p.rows.len().div_ceil(PAGE);
            for (i, row) in p.rows.iter().enumerate().skip(p.page * PAGE).take(PAGE) {
                list = list.child(self.catalog_row(row, i, !p.loading, cx));
            }
            if !p.loading {
                controls = controls
                    .child(
                        self.file_button(
                            if p.ascending {
                                t("Size ↑", "大小 ↑")
                            } else {
                                t("Size ↓", "大小 ↓")
                            },
                            false,
                        )
                        .id("assets-sort")
                        .debug_selector(|| "assets-sort".into())
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(p) = &mut s.attachments.catalog {
                                p.rows.reverse();
                                p.ascending = !p.ascending;
                                p.page = 0;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        self.file_button(t("Verify", "校验"), false)
                            .id("assets-verify")
                            .debug_selector(|| "assets-verify".into())
                            .on_click(cx.listener(|s, _, _, cx| s.asset_job(Job::Verify, cx))),
                    );
                if !self.store.is_read_only() {
                    controls = controls
                        .child(
                            self.file_button(t("Preview cleanup", "预览清理"), false)
                                .id("assets-preview")
                                .debug_selector(|| "assets-preview".into())
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.asset_job(Job::Preview(Cleanup::Unused), cx)
                                })),
                        )
                        .child(
                            self.file_button(
                                t("Clean up old animation previews", "清理旧动图预览"),
                                false,
                            )
                            .id("assets-dotlottie-preview")
                            .debug_selector(|| "assets-dotlottie-preview".into())
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.asset_job(Job::Preview(Cleanup::DotLottie), cx)
                            })),
                        );
                }
                if pages > 1 {
                    controls = controls
                        .child(self.file_button("‹", false).id("assets-prev").on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(p) = &mut s.attachments.catalog {
                                    p.page = p.page.saturating_sub(1);
                                    cx.notify();
                                }
                            }),
                        ))
                        .child(format!("{} / {pages}", p.page + 1))
                        .child(self.file_button("›", false).id("assets-next").on_click(
                            cx.listener(move |s, _, _, cx| {
                                if let Some(p) = &mut s.attachments.catalog {
                                    p.page = (p.page + 1).min(pages - 1);
                                    cx.notify();
                                }
                            }),
                        ));
                }
            }
        }
        if !self.attachments.busy {
            controls = controls.child(
                self.file_button(
                    if p.preview.is_some() {
                        t("Cancel · Esc", "取消 · Esc")
                    } else {
                        t("Close · Esc", "关闭 · Esc")
                    },
                    false,
                )
                .id("assets-close")
                .debug_selector(|| "assets-close".into())
                .on_click(cx.listener(|s, _, _, cx| s.close_asset_center(cx))),
            );
        }
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .child(div().text_xs().child(summary))
            .child(list)
            .child(div().text_xs().child(p.message.clone()))
            .child(controls);
        self.files_frame(
            root,
            w,
            format!(
                "{} · {}",
                t("Attachment manager", "附件管理中心"),
                p.rows.len()
            ),
            body,
        )
    }
}
