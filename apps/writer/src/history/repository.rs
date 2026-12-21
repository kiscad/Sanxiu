//! The open vault is never a restoration target. Opening a verified copy
//! remains a separate, explicit action and uses the normal vault switch.
use super::*;
use crate::sync::browser::Catalog;
use writer_store::drive::VaultBundle;

const PAGE: usize = 50;

#[derive(Default)]
pub(super) struct Panel {
    catalog: Option<Arc<Catalog>>,
    selected: Option<usize>,
    restored: Option<(PathBuf, String)>,
    scroll: gpui_kit::ScrollHandle,
}

enum Done {
    Listed(Catalog),
    Verified,
    Exported,
    Restored(PathBuf, String),
    Cancelled,
}

impl WriterWorkspace {
    pub(super) fn show_repository(&mut self, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        self.backup_panel.repository = Some(Panel::default());
        self.status_banner.clear();
        cx.notify();
    }

    fn repository_job(
        &mut self,
        future: impl Future<Output = Result<Done, String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.backup_busy = true;
        self.status_banner = self
            .ui
            .text("Checking recovery files…", "正在检查恢复文件…")
            .into();
        let generation = self.generation;
        let task = cx.background_spawn(future);
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.backup_busy = false;
                let Some(panel) = &mut s.backup_panel.repository else {
                    return;
                };
                s.status_banner = match result {
                    Ok(Done::Listed(catalog)) => {
                        panel.catalog = Some(Arc::new(catalog));
                        panel.selected = None;
                        panel.restored = None;
                        panel.scroll.scroll_to_item(0);
                        s.ui.text(
                            "Select a version · HEAD marks each branch tip",
                            "请选择版本。HEAD 表示各分支末端",
                        )
                        .into()
                    }
                    Ok(Done::Verified) => {
                        s.ui.text("All versions verified", "全部版本校验通过")
                            .into()
                    }
                    Ok(Done::Exported) => {
                        s.ui.text("Standalone bundle saved", "已导出独立恢复包")
                            .into()
                    }
                    Ok(Done::Restored(path, id)) => {
                        let label = s.ui.text("Restored and verified", "已恢复并校验");
                        let message = format!("{label} · {}", path.display());
                        panel.restored = Some((path, id));
                        message
                    }
                    Ok(Done::Cancelled) => String::new(),
                    Err(e) => format!("{} · {e}", s.ui.text("Recovery failed", "恢复操作失败")),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn repository_action(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.backup_busy {
            return;
        }
        let Some(panel) = &mut self.backup_panel.repository else {
            return;
        };
        match key {
            "escape" => {
                self.backup_panel.repository = None;
                self.status_banner.clear();
                cx.notify();
            }
            "d" | "f" => {
                let folder = key == "d";
                let picked = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                    files: !folder,
                    directories: folder,
                    multiple: false,
                    prompt: Some(
                        if folder {
                            self.ui.text("Choose an offline repository", "选择离线仓库")
                        } else {
                            self.ui.text("Choose a recovery bundle", "选择恢复包")
                        }
                        .into(),
                    ),
                });
                self.repository_job(
                    async move {
                        match picked.await {
                            Ok(Ok(Some(paths))) if paths.len() == 1 => {
                                Catalog::open(&paths[0]).map(Done::Listed)
                            }
                            Ok(Ok(None)) => Ok(Done::Cancelled),
                            _ => Err("Cannot select a recovery source · 无法选择恢复来源".into()),
                        }
                    },
                    cx,
                );
            }
            "o" => {
                let Some((path, id)) = panel.restored.clone() else {
                    return;
                };
                if VaultBundle::local_id(&path).ok().as_ref() != Some(&id) {
                    self.status_banner = self
                        .ui
                        .text(
                            "The restored vault changed or was moved",
                            "已恢复的文库已变化或被移动",
                        )
                        .into();
                    cx.notify();
                    return;
                }
                let generation = self.generation;
                self.switch_to_path(path, window, cx);
                if self.generation == generation {
                    self.status_banner.clone_from(&self.prefs_notice);
                    cx.notify();
                }
            }
            _ => {
                let Some(catalog) = panel.catalog.clone() else {
                    return;
                };
                match key {
                    "pageup" | "pagedown" => {
                        let current = panel.selected.unwrap_or(0) / PAGE;
                        let page = if key == "pageup" {
                            current.saturating_sub(1)
                        } else {
                            current + 1
                        };
                        self.select_repository_version(
                            (page * PAGE).min(catalog.versions.len() - 1),
                            cx,
                        );
                    }
                    "up" | "down" => {
                        let next = match (panel.selected, key) {
                            (Some(i), "up") => i.saturating_sub(1),
                            (Some(i), _) => (i + 1).min(catalog.versions.len() - 1),
                            _ => 0,
                        };
                        self.select_repository_version(next, cx);
                    }
                    "v" => self.repository_job(
                        async move { catalog.verify().map(|_| Done::Verified) },
                        cx,
                    ),
                    "e" | "r" => {
                        let Some(version) = panel
                            .selected
                            .and_then(|i| catalog.versions.get(i))
                            .cloned()
                        else {
                            return;
                        };
                        let restore = key == "r";
                        let id = &version.id[..12];
                        let suggested = if restore {
                            format!("Sanxiu-Recovered-{id}")
                        } else {
                            format!("Sanxiu-{id}.bundle")
                        };
                        let picked = cx.prompt_for_new_path(
                            self.data_root.parent().unwrap_or(&self.data_root),
                            Some(&suggested),
                        );
                        self.repository_job(
                            async move {
                                let mut path = match picked.await {
                                    Ok(Ok(Some(path))) => path,
                                    Ok(Ok(None)) => return Ok(Done::Cancelled),
                                    _ => {
                                        return Err(
                                            "Cannot select a destination · 无法选择目标位置".into(),
                                        );
                                    }
                                };
                                if !restore && path.extension().is_none() {
                                    path.set_extension("bundle");
                                }
                                version.recover(&path, restore)?;
                                if restore {
                                    let id =
                                        VaultBundle::local_id(&path).map_err(|e| e.to_string())?;
                                    Ok(Done::Restored(path, id))
                                } else {
                                    Ok(Done::Exported)
                                }
                            },
                            cx,
                        );
                    }
                    _ => (),
                }
            }
        }
    }

    fn select_repository_version(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        let Some(panel) = &mut self.backup_panel.repository else {
            return;
        };
        panel.selected = Some(index);
        panel.scroll.scroll_to_item(index % PAGE);
        panel.restored = None;
        self.status_banner = self
            .ui
            .text(
                "Restore to a new folder. Your current vault stays open.",
                "请恢复到新目录。当前文库会保持打开。",
            )
            .into();
        cx.notify();
    }

    pub(super) fn render_repository(
        &self,
        panel: &Panel,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let theme = self.theme();
        let text = |en, zh| self.ui.text(en, zh);
        let button = |key: &'static str, label: &'static str, primary: bool| {
            div()
                .id(gpui_kit::ElementId::Name(
                    format!("repository-action-{key}").into(),
                ))
                .role(Role::Button)
                .aria_label(label)
                .aria_keyshortcuts(key)
                .rounded(px(6.))
                .px(px(9.))
                .py(px(6.))
                .text_xs()
                .cursor_pointer()
                .bg(if primary {
                    theme.active_selection_bg
                } else {
                    theme.bg_button
                })
                .text_color(if primary {
                    theme.active_selection_fg
                } else {
                    theme.fg_primary
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, _, w, cx| s.repository_action(key, w, cx)),
                )
                .child(label)
        };
        let mut header = div().flex().gap(px(6.)).items_center().flex_wrap();
        let mut footer = div().flex().gap(px(6.)).items_center().flex_wrap();
        let mut rows = div()
            .id("repository-versions")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .track_scroll(&panel.scroll)
            .flex()
            .flex_col()
            .gap(px(3.));
        if !self.backup_busy {
            header = header
                .child(button("escape", text("Back", "返回"), false))
                .child(button("d", text("Repository…", "选择离线仓库…"), false))
                .child(button("f", text("Bundle…", "选择独立包…"), false));
            if panel.catalog.is_some() {
                header = header.child(button("v", text("Verify all", "校验全部"), false));
            }
            if panel.selected.is_some() {
                footer = footer
                    .child(button("e", text("Export bundle…", "导出独立包…"), false))
                    .child(button(
                        "r",
                        text("Restore to new folder…", "恢复到新目录…"),
                        panel.restored.is_none(),
                    ));
                if panel.restored.is_some() {
                    footer = footer.child(button(
                        "o",
                        text("Open restored vault", "打开恢复的文库"),
                        true,
                    ));
                }
            }
        }
        if let Some(catalog) = &panel.catalog {
            let offset = panel.selected.unwrap_or(0) / PAGE * PAGE;
            if !self.backup_busy && catalog.versions.len() > PAGE {
                if offset > 0 {
                    header = header.child(button("pageup", text("Prev", "上一页"), false));
                }
                if offset + PAGE < catalog.versions.len() {
                    header = header.child(button("pagedown", text("Next", "下一页"), false));
                }
                header = header.child(div().text_xs().child(format!(
                    "{}/{}",
                    offset / PAGE + 1,
                    catalog.versions.len().div_ceil(PAGE)
                )));
            }
            for (i, v) in catalog.versions.iter().enumerate().skip(offset).take(PAGE) {
                let selected = panel.selected == Some(i);
                let kind = if v.head {
                    "HEAD"
                } else if v.channel.is_empty() {
                    text("Bundle", "独立包")
                } else {
                    text("History", "历史")
                };
                let label = format!(
                    "{kind}  ·  {}  ·  {} {}  ·  {}",
                    timestamp(v.when),
                    v.sheets,
                    text("notes", "篇笔记"),
                    &v.id[..12]
                );
                let details = if v.channel.is_empty() {
                    format!("{}  {}", text("Digest", "内容摘要"), &v.digest[..16])
                } else {
                    format!(
                        "{}  {}    ·    {}  {}    ·    {}  {}",
                        text("Namespace", "同步名标识"),
                        v.channel,
                        text("Device label", "设备标签"),
                        v.device.as_deref().unwrap_or(text("Unknown", "未知")),
                        text("Digest", "内容摘要"),
                        &v.digest[..16]
                    )
                };
                rows = rows.child(
                    div()
                        .id(("repo-version", i))
                        .role(Role::Button)
                        .aria_label(format!("{label} {details}"))
                        .aria_selected(selected)
                        .flex_shrink_0()
                        .rounded(px(6.))
                        .p(px(8.))
                        .text_xs()
                        .cursor_pointer()
                        .bg(if selected {
                            theme.active_selection_bg
                        } else {
                            theme.bg_popover
                        })
                        .text_color(if selected {
                            theme.active_selection_fg
                        } else {
                            theme.fg_primary
                        })
                        .when(!selected, |r| r.hover(|r| r.bg(theme.bg_button_hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |s, _, _, cx| s.select_repository_version(i, cx)),
                        )
                        .child(label)
                        .child(div().mt(px(3.)).child(details)),
                );
            }
        } else {
            rows=rows.child(div().p(px(12.)).text_sm().child(text("Choose an offline copy containing all .bundle and .object files, or a standalone recovery bundle. Your current notes will remain unchanged.","选择包含全部 .bundle 和 .object 文件的离线仓库副本，或选择单独导出的恢复包。不会覆盖当前文库。")));
        }
        div()
            .id("vault-recovery")
            .role(Role::Dialog)
            .occlude()
            .w(px(width))
            .h(px(height))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(12.))
            .shadow_lg()
            .bg(theme.bg_popover)
            .text_color(theme.fg_primary)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_sm()
                    .child(text("Restore a library", "恢复整个文库")),
            )
            .child(header)
            .child(rows)
            .child(
                div()
                    .id("repository-status")
                    .role(Role::Status)
                    .max_h(px(60.))
                    .overflow_y_scroll()
                    .text_xs()
                    .text_color(theme.fg_secondary)
                    .child(self.status_banner.clone()),
            )
            .child(footer)
            .into_any_element()
    }
}
