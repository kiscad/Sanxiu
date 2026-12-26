use super::*;

const PAGE: usize = 40;
impl WriterWorkspace {
    pub(crate) fn open_markdown_folder(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) || self.sync.busy() {
            return;
        }
        self.markdown_panel = Panel::default();
        self.enter_overlay(OverlayMode::MarkdownFolder, w, cx);
    }
    fn pick_markdown(&mut self, import: bool, cx: &mut Context<Self>) {
        if self.markdown_panel.busy || (import && self.store.is_read_only()) {
            return;
        }
        let request = uuid::Uuid::new_v4();
        self.markdown_panel = Panel {
            request,
            busy: true,
            ..Default::default()
        };
        let from = import.then(|| {
            cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                directories: true,
                files: false,
                multiple: false,
                prompt: Some(
                    self.ui
                        .text("Import Markdown folder", "导入 Markdown 文件夹")
                        .into(),
                ),
            })
        });
        let to = (!import).then(|| {
            cx.prompt_for_new_path(
                self.data_root.parent().unwrap_or(&self.data_root),
                Some("Sanxiu Markdown"),
            )
        });
        cx.spawn(async move |this, cx| {
            let picked: Outcome<Option<PathBuf>> = async {
                if let Some(from) = from {
                    Ok(from
                        .await
                        .map_err(message)?
                        .map_err(message)?
                        .and_then(|v| v.into_iter().next()))
                } else {
                    to.unwrap().await.map_err(message)?.map_err(message)
                }
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                if s.markdown_panel.request != request {
                    return;
                }
                s.markdown_panel.busy = false;
                match picked {
                    Ok(Some(path)) => s.scan_markdown(path, import, false, cx),
                    Err(e) => s.markdown_panel.status = e,
                    Ok(None) => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn scan_markdown(&mut self, path: PathBuf, import: bool, copies: bool, cx: &mut Context<Self>) {
        if self.markdown_panel.busy {
            return;
        }
        let request = uuid::Uuid::new_v4();
        self.markdown_panel = Panel {
            request,
            busy: true,
            status: self.ui.text("Preparing preview…", "正在准备预览…").into(),
            ..Default::default()
        };
        let vault = self.data_root.clone();
        let job = cx.background_spawn(async move {
            if import {
                preview_import(&vault, &path, copies)
            } else {
                preview_export(&vault, &path)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                let p = &mut s.markdown_panel;
                if p.request != request {
                    return;
                }
                p.busy = false;
                match result {
                    Ok(plan) => {
                        p.status = if plan.report.failed() {
                            s.ui.text(
                                "Resolve failed items and preview again.",
                                "请处理失败项后重新预览。",
                            )
                            .into()
                        } else {
                            plan.root.display().to_string()
                        };
                        p.plan = Some(plan);
                    }
                    Err(e) => p.status = e,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_markdown(&mut self, cx: &mut Context<Self>) {
        if self.markdown_panel.busy
            || self.sync.busy()
            || !self
                .markdown_panel
                .plan
                .as_ref()
                .is_some_and(Plan::can_apply)
        {
            return;
        }
        let p = &mut self.markdown_panel;
        let plan = p.plan.take().unwrap();
        let imported = matches!(plan.work, Work::Import(_));
        let count = plan.report.notes;
        let root = plan.root.clone();
        p.status = self.ui.text("Writing…", "正在写入…").into();
        p.applying = true;
        p.busy = true;
        let request = p.request;
        let generation = self.generation;
        let store = self.store.clone();
        let job = cx.background_spawn(async move { plan.apply(Some(&store)) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation || s.markdown_panel.request != request {
                    return;
                }
                if imported {
                    s.refresh_lists();
                    s.invalidate_quick_open();
                }
                let p = &mut s.markdown_panel;
                p.applying = false;
                p.busy = false;
                p.status = match result {
                    Ok(()) => format!(
                        "{} · {count} · {}",
                        s.ui.text("Completed", "已完成"),
                        root.display()
                    ),
                    Err(e) => format!(
                        "{} · {e}",
                        s.ui.text("Check the result before retrying", "请核对结果后再重试")
                    ),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn render_markdown_folder(
        &self,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let t = |en, zh| self.ui.text(en, zh);
        let theme = self.theme();
        let p = &self.markdown_panel;
        let mut actions = div().flex().flex_wrap().gap(px(8.));
        let mut footer = div().flex().items_center().gap(px(8.)).flex_wrap();
        if !p.busy {
            if !self.store.is_read_only() {
                actions = actions.child(
                    self.file_button(t("Choose import folder…", "选择导入目录…"), false)
                        .id("md-import")
                        .debug_selector(|| "md-import".into())
                        .on_click(cx.listener(|s, _, _, cx| s.pick_markdown(true, cx))),
                );
            }
            actions = actions.child(
                self.file_button(t("Choose new export folder…", "选择导出新目录…"), false)
                    .id("md-export")
                    .debug_selector(|| "md-export".into())
                    .on_click(cx.listener(|s, _, _, cx| s.pick_markdown(false, cx))),
            );
        }
        if !p.applying {
            footer = footer.child(
                self.file_button(t("Close · Esc", "关闭 · Esc"), false)
                    .id("md-close")
                    .on_click(cx.listener(|s, _, w, cx| s.leave_overlay(w, cx))),
            );
        }
        let mut rows = div()
            .id(("md-preview", p.page))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .text_sm();
        if let Some(plan) = &p.plan {
            let r = &plan.report;
            let import = matches!(plan.work, Work::Import(_));
            if import {
                let copies = r.operation == "import-copies";
                let path = plan.root.clone();
                actions = actions.child(
                    self.file_button(
                        if copies {
                            t("Switch to skip", "改为跳过重复项")
                        } else {
                            t("Import copies instead", "改为导入副本")
                        },
                        false,
                    )
                    .id("md-copies")
                    .debug_selector(|| "md-copies".into())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.scan_markdown(path.clone(), true, !copies, cx)
                    })),
                );
            }
            rows = rows.child(format!(
                "{} · {} {} · {} {} · {} {}",
                match r.operation {
                    "export" => t("Export", "导出"),
                    "import-copies" => t("Import copies", "导入副本"),
                    _ => t("Skip duplicates", "跳过重复项"),
                },
                r.notes,
                t("notes", "篇笔记"),
                r.assets,
                t("files", "个附件"),
                r.skipped,
                t("skipped", "项跳过")
            ));
            for row in r.items.iter().skip(p.page * PAGE).take(PAGE) {
                rows = rows.child(
                    div()
                        .py(px(5.))
                        .child(format!("{:?} · {}", row.status, row.source_id))
                        .child(div().text_xs().child(row.details.join(" · "))),
                );
            }
            if p.page > 0 {
                footer = footer.child(
                    self.file_button(t("Previous", "上一页"), false)
                        .id("md-prev")
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.markdown_panel.page = s.markdown_panel.page.saturating_sub(1);
                            cx.notify();
                        })),
                );
            }
            if (p.page + 1) * PAGE < r.items.len() {
                footer = footer.child(
                    self.file_button(t("Next", "下一页"), false)
                        .id("md-next")
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.markdown_panel.page += 1;
                            cx.notify();
                        })),
                );
            }
            if plan.can_apply() {
                footer = footer.child(
                    self.file_button(
                        if import {
                            t("Confirm import", "确认导入")
                        } else {
                            t("Confirm export", "确认导出")
                        },
                        true,
                    )
                    .id("md-apply")
                    .debug_selector(|| "md-apply".into())
                    .on_click(cx.listener(|s, _, _, cx| s.apply_markdown(cx))),
                );
            }
        } else if !p.busy {
            rows=rows.child(t("Preview first. Re-imports skip identical paths with the same content. Copies always create new notes. Existing notes are never overwritten.",
                "先预览再执行。默认跳过路径、正文和附件内容相同的已导入笔记。选择副本会新建笔记。两种模式均不会覆盖原笔记。"));
        }
        div().rounded(px(10.)).p(px(16.)).bg(theme.bg_popover).text_color(theme.fg_primary)
            .w(px((f32::from(w.viewport_size().width)-32.).clamp(260.,690.)))
            .h(px((f32::from(w.viewport_size().height)-32.).clamp(180.,545.)))
            .flex().flex_col().gap(px(10.))
            .child(t("Markdown folder migration","全库 Markdown 迁移")).child(actions)
            .child(div().text_xs().child(t("Inline Markdown links only. No history, trash, drafts, project settings, tags, pins or reading positions. Hidden files are skipped.",
                "只转换行内 Markdown 链接。跳过隐藏文件，不保留历史、废纸篓、草稿、项目设置、标签、置顶和阅读位置。")))
            .child(div().text_sm().child(p.status.clone())).child(rows).child(footer).into_any_element()
    }
}
