//! Settings, focus and vault-specific input hints.
use super::*;
type Root = gpui_kit::Stateful<gpui_kit::Div>;
impl WriterWorkspace {
    pub(super) fn localize_window(&self, w: &mut Window, cx: &mut Context<Self>) {
        w.set_window_title(brand::window_name(self.ui.chinese));
        mac::refresh(self.ui.chinese, cx);
        for (input, en, zh) in [
            (
                &self.quick_open_input,
                "Type title or text to Quick Open...",
                "搜索标题或正文…",
            ),
            (
                &self.find_input,
                "Find in current note...",
                "在当前笔记中查找…",
            ),
            (&self.replace_input, "Replace with...", "替换为…"),
            (&self.rename_input, "Enter new group name...", "输入组名…"),
            (
                &self.sheet_filter_input,
                "Filter notes in group...",
                "筛选当前组…",
            ),
            (
                &self.project_name_input,
                "Project name, e.g. Circuit design",
                "项目名称…",
            ),
            (
                &self.external_folder_input,
                "Absolute folder path...",
                "外部文件夹绝对路径…",
            ),
            (
                &self.vault_path_input,
                "Vault directory path...",
                "文库绝对路径…",
            ),
            (
                &self.font_search_input,
                "Filter installed fonts...",
                "查找已安装的字体…",
            ),
        ] {
            input.update(cx, |field, cx| {
                field.set_placeholder(self.ui.text(en, zh), w, cx)
            });
        }
    }
    fn font_label(&self, value: &str) -> String {
        match value {
            "System Default" => self.ui.text("System Default", "系统默认").into(),
            "Auto" => self.ui.text("Auto", "自动").into(),
            _ => value.to_owned(),
        }
    }
    pub(super) fn cycle_preferences(
        &mut self,
        reverse: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use PrefsTab::*;
        self.prefs_scroll.set_offset(Default::default());
        self.prefs_tab = match (self.prefs_tab, reverse) {
            (General, false) | (Markdown, true) => FontsTheme,
            (FontsTheme, false) | (Sync, true) => Markdown,
            (Markdown, false) | (Shortcuts, true) => Sync,
            (Sync, false) | (General, true) => Shortcuts,
            _ => General,
        };
        self.open_font_picker = None;
        self.shortcuts.cancel();
        if self.prefs_tab == PrefsTab::Shortcuts {
            self.open_shortcut_settings(w, cx);
        } else {
            w.focus(&self.shell_focus, cx);
        }
        cx.notify();
    }

    pub(super) fn render_preferences(
        &self,
        mut root: Root,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Root {
        let theme = self.theme();
        let bg_chrome = theme.bg_toolbar;
        let fg = theme.fg_primary;
        let hairline = theme.hairline;
        let muted = theme.fg_muted;
        let active_bg = theme.active_selection_bg;
        let btn_bg = theme.bg_button;
        let viewport_w = f32::from(window.viewport_size().width);
        // Preferences modal (Vault directory, Fonts, Theme, Markdown & Editor behavior — persisted in <vault>/preferences.json)

        let viewport_h = f32::from(window.viewport_size().height);
        let compact = viewport_w < 620. || viewport_h < 520.;
        let margin = if compact { 10. } else { 24. };
        let modal_w = (viewport_w - 2. * margin).clamp(1., 660.);
        let modal_left = ((viewport_w - modal_w) * 0.5).max(0.);
        let narrow = modal_w < 544.;
        let top = if compact { 10. } else { 52. };
        let padding = if compact { 10. } else { 16. };
        let gap = if compact { 7. } else { 12. };
        let tab_rows = if modal_w < 332. {
            3.
        } else if narrow {
            2.
        } else {
            1.
        };
        let chrome = 2. * (padding + gap) + 29. + 34. * tab_rows;
        let available = (viewport_h - top - margin).max(1.);

        let tab_btn = |id: &'static str, label: &'static str, tab: PrefsTab| {
            let active = self.prefs_tab == tab;
            div()
                .id(id)
                .role(gpui_kit::Role::Button)
                .aria_label(label)
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(5.0))
                .bg(if active { active_bg } else { btn_bg })
                .text_color(if active {
                    theme.active_selection_fg
                } else {
                    fg
                })
                .cursor_pointer()
                .tab_index(0)
                .focus(|s| s.bg(theme.accent).text_color(theme.accent_ink))
                .on_click(cx.listener(move |this, _, w, cx| {
                    cx.stop_propagation();
                    this.open_font_picker = None;
                    w.focus(&this.shell_focus, cx);
                    this.shortcuts.cancel();
                    this.prefs_scroll.set_offset(Default::default());
                    this.prefs_tab = tab;
                    if tab == PrefsTab::Shortcuts {
                        this.open_shortcut_settings(w, cx);
                    } else if tab == PrefsTab::Sync {
                        this.refresh_tailscale_discovery(cx);
                    }
                    cx.notify();
                }))
                .child(label)
        };

        let mut body = div()
            .id("prefs-body-scroll")
            .max_h(px((available - chrome).clamp(60., 460.)))
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.prefs_scroll)
            .flex()
            .flex_col()
            .gap(px(12.0));

        match self.prefs_tab {
            PrefsTab::Sync => body = body.child(self.sync_panel(narrow, cx)),
            PrefsTab::Shortcuts => body = body.child(self.shortcut_help(window, cx)),
            PrefsTab::General => {
                body = body.child(self.list_preferences(cx));
                let prefs_file = WriterPreferences::file_path(&self.data_root);
                body = body
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .child(self.ui.text("Vault Directory","文库目录")),
                                )
                                .child(
                                    div()
                                        .text_color(muted)
                                        .child(self.ui.text("Your vault contains notes, assets, web captures and profile preferences.","文库目录内包含笔记、附件、剪藏和当前环境的设置文件。")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(Input::new(&self.vault_path_input)),
                                        )
                                        .child(
                                            div()
                                                .id("btn-prefs-switch-vault").role(gpui_kit::Role::Button).aria_label(self.ui.text("Use vault","使用此文库"))
                                                .px(px(10.0))
                                                .py(px(4.0))
                                                .rounded(px(5.0))
                                                .bg(active_bg)
                                                .text_color(theme.active_selection_fg)
                                                .cursor_pointer()
                                                .tab_index(0).focus(|s|s.bg(theme.accent).text_color(theme.accent_ink)).on_click(cx.listener(|this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.after_save(window,cx,Self::switch_vault_directory);
                                                    }),
                                                )
                                                .child(self.ui.text("Use Vault","使用此文库")),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_color(muted)
                                        .min_w_0().child(format!("{} · {}",self.ui.text("Config file","设置文件"), prefs_file.display())),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(8.))
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(hairline)
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.))
                                        .child(
                                            div()
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .child(self.ui.text("External Folders", "外部文件夹")),
                                        )
                                        .child(
                                            div().text_color(muted).child(self.ui.text(
                                                "Import read-only Markdown copies from a folder outside this vault.",
                                                "从文库外的文件夹导入只读 Markdown 副本。",
                                            )),
                                        )
                                        .when_some(self.external_mount_path.as_ref(), |el, path| {
                                            el.child(div().text_color(muted).truncate().child(format!(
                                                "{} · {}",
                                                self.ui.text("Mounted", "已挂载"),
                                                path.display()
                                            )))
                                        }),
                                )
                                .child(
                                    div()
                                        .id("btn-prefs-external-folder")
                                        .debug_selector(|| "btn-prefs-external-folder".into())
                                        .role(gpui_kit::Role::Button)
                                        .aria_label(self.ui.text("Manage external folders", "管理外部文件夹"))
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(5.0))
                                        .bg(btn_bg)
                                        .text_color(fg)
                                        .flex_shrink_0()
                                        .cursor_pointer()
                                        .hover(|h| h.bg(theme.bg_button_hover))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.open_external_folder_dialog(window, cx);
                                        }))
                                        .child(self.ui.text("Manage", "管理")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(6.))
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(hairline)
                                .child(self.ui.text("Default Export Format","默认导出格式"))
                                .child({
                                    let mut fmt_row = div().flex().flex_wrap().gap(px(4.0));
                                    for format in delivery::FORMATS {
                                        let key = format.preference_key();
                                        let lbl = if format == ExportFormatKind::PlainText {self.ui.text("Text","纯文本")} else {format.label()};
                                        let sel = self.prefs.default_export_format == key;
                                        fmt_row = fmt_row.child(
                                            div()
                                                .id(gpui_kit::ElementId::Name(
                                                    format!("prefs-exp-{key}").into(),
                                                ))
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(if sel { active_bg } else { btn_bg })
                                                .text_color(if sel {
                                                    theme.active_selection_fg
                                                } else {
                                                    fg
                                                })
                                                .cursor_pointer()
                                                .tab_index(0).focus(|s|s.bg(theme.accent).text_color(theme.accent_ink)).on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.prefs.default_export_format =
                                                            key.to_string();
                                                        this.apply_preferences_to_ui(true, cx);
                                                    }),
                                                )
                                                .child(lbl),
                                        );
                                    }
                                    fmt_row
                                }),
                        )
                        .child(self.render_update_preferences(cx));
            }
            PrefsTab::FontsTheme => {
                let filter_q = self
                    .font_search_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_ascii_lowercase();

                let render_font_picker_row =
                    |slot: FontPickerSlot,
                     id_prefix: &'static str,
                     title: &'static str,
                     subtitle: &'static str,
                     default_label: &'static str,
                     current: &str,
                     installed: &[String],
                     show_ligature_check: bool,
                     code_ligatures: bool| {
                        let is_open = self.open_font_picker == Some(slot);
                        let mut right_controls =
                            div().flex().flex_wrap().items_center().gap(px(8.0));

                        if show_ligature_check {
                            right_controls = right_controls.child(
                                div()
                                    .id("prefs-code-ligatures")
                                    .role(gpui_kit::Role::Button)
                                    .aria_label(self.ui.text("Ligatures", "连字"))
                                    .px(px(7.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(if code_ligatures { active_bg } else { hairline })
                                    .bg(if code_ligatures { active_bg } else { btn_bg })
                                    .text_color(if code_ligatures {
                                        theme.active_selection_fg
                                    } else {
                                        fg
                                    })
                                    .cursor_pointer()
                                    .tab_index(0)
                                    .focus(|s| s.bg(theme.accent).text_color(theme.accent_ink))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.prefs.code_ligatures = !this.prefs.code_ligatures;
                                        this.apply_preferences_to_ui(true, cx);
                                    }))
                                    .child(if code_ligatures {
                                        self.ui.text("☑ Ligatures", "☑ 连字")
                                    } else {
                                        self.ui.text("☐ Ligatures", "☐ 连字")
                                    }),
                            );
                        }

                        right_controls = right_controls.child(
                            div()
                                .id(gpui_kit::ElementId::Name(
                                    format!("prefs-picker-btn-{id_prefix}").into(),
                                ))
                                .min_w(px(140.0))
                                .max_w(px(280.0))
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(if is_open { active_bg } else { hairline })
                                .bg(btn_bg)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .tab_index(0)
                                .focus(|s| s.bg(theme.accent).text_color(theme.accent_ink))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if this.open_font_picker == Some(slot) {
                                        this.open_font_picker = None;
                                        window.focus(&this.shell_focus, cx);
                                    } else {
                                        this.open_font_picker = Some(slot);
                                        window.focus(
                                            &this.font_search_input.read(cx).focus_handle(cx),
                                            cx,
                                        );
                                        this.font_search_input.update(cx, |inp, cx| {
                                            inp.set_value(String::new(), window, cx);
                                        });
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(self.font_label(current)),
                                )
                                .child(div().text_color(muted).child(if is_open {
                                    "▴"
                                } else {
                                    "▾"
                                })),
                        );

                        let mut wrap = div().flex().flex_col().gap(px(6.0)).child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .when(narrow, |e| e.flex_col().items_start())
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .min_w_0()
                                        .flex_col()
                                        .child(div().child(title))
                                        .child(div().text_color(muted).child(subtitle)),
                                )
                                .child(right_controls),
                        );

                        if is_open {
                            let mut options: Vec<String> = Vec::with_capacity(installed.len() + 1);
                            options.push(default_label.to_string());
                            for fam in installed {
                                if filter_q.is_empty() || fonts::matches(fam, &filter_q) {
                                    options.push(fam.clone());
                                }
                            }

                            let mut list_box = div()
                                .id(gpui_kit::ElementId::Name(
                                    format!("prefs-picker-list-{id_prefix}").into(),
                                ))
                                .max_h(px(180.0))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(px(2.0));

                            for (opt_idx, fam) in options.into_iter().enumerate() {
                                let is_sel = current.eq_ignore_ascii_case(&fam);
                                let fam_pick = fam.clone();
                                let preview_sample = match slot {
                                    FontPickerSlot::Cjk => "中文排版，字里行间",
                                    FontPickerSlot::Latin => "Designing Text 123",
                                    FontPickerSlot::Code => "fn main() => !=",
                                };
                                let is_default_opt = opt_idx == 0;
                                list_box = list_box.child(
                                        div()
                                            .id(gpui_kit::ElementId::Name(
                                                format!("prefs-opt-{id_prefix}-{opt_idx}").into(),
                                            ))
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(4.0))
                                            .bg(if is_sel { active_bg } else { theme.bg_popover })
                                            .text_color(if is_sel {
                                                theme.active_selection_fg
                                            } else {
                                                fg
                                            })
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .tab_index(0).focus(|s|s.bg(theme.accent).text_color(theme.accent_ink)).on_click(cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    match slot {
                                                        FontPickerSlot::Cjk => {
                                                            this.prefs.font_cjk = fam_pick.clone();
                                                        }
                                                        FontPickerSlot::Latin => {
                                                            this.prefs.font_latin =
                                                                fam_pick.clone();
                                                        }
                                                        FontPickerSlot::Code => {
                                                            this.prefs.font_code = fam_pick.clone();
                                                        }
                                                    }
                                                    this.open_font_picker = None;
                                                    window.focus(&this.shell_focus, cx);
                                                    this.apply_preferences_to_ui(true, cx);
                                                }),
                                            )
                                            .child(self.font_label(&fam))
                                            .child(
                                                div()
                                                    .text_color(if is_sel {
                                                        theme.active_selection_fg
                                                    } else {
                                                        muted
                                                    })
                                                    .when(!is_default_opt, |el| el.font_family(fam))
                                                    .when(
                                                        slot == FontPickerSlot::Code,
                                                        |el| {
                                                            el.font_features(if code_ligatures {
                                                                sanxiu_ui::code_highlight::code_ligature_features()
                                                            } else {
                                                                sanxiu_ui::code_highlight::code_no_ligature_features()
                                                            })
                                                        },
                                                    )
                                                    .child(preview_sample),
                                            ),
                                    );
                            }

                            wrap = wrap.child(
                                div()
                                    .p(px(8.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(hairline)
                                    .bg(bg_chrome)
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(Input::new(&self.font_search_input))
                                    .child(list_box),
                            );
                        }

                        wrap
                    };

                let cjk_fonts = installed_cjk_fonts();
                let latin_fonts = installed_latin_fonts();
                let code_fonts = installed_code_fonts();

                body = body
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(self.ui.text("Theme", "主题"))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("prefs-theme-light")
                                            .role(gpui_kit::Role::Button)
                                            .aria_label(self.ui.text("Light theme", "浅色主题"))
                                            .px(px(10.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(if self.prefs.theme == ThemeMode::Light {
                                                active_bg
                                            } else {
                                                btn_bg
                                            })
                                            .text_color(if self.prefs.theme == ThemeMode::Light {
                                                theme.active_selection_fg
                                            } else {
                                                fg
                                            })
                                            .cursor_pointer()
                                            .tab_index(0)
                                            .focus(|s| {
                                                s.bg(theme.accent).text_color(theme.accent_ink)
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prefs.theme = ThemeMode::Light;
                                                this.apply_preferences_to_ui(true, cx);
                                            }))
                                            .child(self.ui.text("Light", "浅色")),
                                    )
                                    .child(
                                        div()
                                            .id("prefs-theme-dark")
                                            .role(gpui_kit::Role::Button)
                                            .aria_label(self.ui.text("Dark theme", "深色主题"))
                                            .px(px(10.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(if self.prefs.theme == ThemeMode::Dark {
                                                active_bg
                                            } else {
                                                btn_bg
                                            })
                                            .text_color(if self.prefs.theme == ThemeMode::Dark {
                                                theme.active_selection_fg
                                            } else {
                                                fg
                                            })
                                            .cursor_pointer()
                                            .tab_index(0)
                                            .focus(|s| {
                                                s.bg(theme.accent).text_color(theme.accent_ink)
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prefs.theme = ThemeMode::Dark;
                                                this.apply_preferences_to_ui(true, cx);
                                            }))
                                            .child(self.ui.text("Dark", "深色")),
                                    ),
                            ),
                    )
                    .child(render_font_picker_row(
                        FontPickerSlot::Cjk,
                        "cjk",
                        self.ui.text("Chinese / CJK Font", "中文与 CJK 字体"),
                        self.ui.text(
                            "For CJK text in prose and tables",
                            "用于正文和表格中的汉字及全角标点",
                        ),
                        "System Default",
                        &self.prefs.font_cjk,
                        cjk_fonts,
                        false,
                        false,
                    ))
                    .child(render_font_picker_row(
                        FontPickerSlot::Latin,
                        "latin",
                        self.ui.text("English / Latin Font", "英文与拉丁字体"),
                        self.ui.text(
                            "For Latin letters, digits and punctuation",
                            "用于英文字母、数字和半角标点",
                        ),
                        "System Default",
                        &self.prefs.font_latin,
                        latin_fonts,
                        false,
                        false,
                    ))
                    .child(render_font_picker_row(
                        FontPickerSlot::Code,
                        "code",
                        self.ui.text("Code Monospace Font", "等宽代码字体"),
                        self.ui.text(
                            "Used for fenced code blocks & inline code spans",
                            "用于代码块和行内代码",
                        ),
                        "Auto",
                        &self.prefs.font_code,
                        code_fonts,
                        true,
                        self.prefs.code_ligatures,
                    ))
                    .child(div().text_xs().text_color(muted).child(fonts::sample(
                        window,
                        &self.prefs,
                        fg,
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt(px(6.0))
                            .border_t_1()
                            .border_color(hairline)
                            .child(self.ui.text("Font Size", "字号"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("prefs-fsize-dec")
                                            .role(gpui_kit::Role::Button)
                                            .aria_label(self.ui.text("Smaller text", "减小字号"))
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(btn_bg)
                                            .cursor_pointer()
                                            .tab_index(0)
                                            .focus(|s| {
                                                s.bg(theme.accent).text_color(theme.accent_ink)
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prefs.font_size_px = (this.prefs.font_size_px
                                                    - 0.5)
                                                    .clamp(12.0, 28.0);
                                                this.apply_preferences_to_ui(true, cx);
                                            }))
                                            .child("A-"),
                                    )
                                    .child(format!("{:.1} px", self.prefs.font_size_px))
                                    .child(
                                        div()
                                            .id("prefs-fsize-inc")
                                            .role(gpui_kit::Role::Button)
                                            .aria_label(self.ui.text("Larger text", "增大字号"))
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(btn_bg)
                                            .cursor_pointer()
                                            .tab_index(0)
                                            .focus(|s| {
                                                s.bg(theme.accent).text_color(theme.accent_ink)
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prefs.font_size_px = (this.prefs.font_size_px
                                                    + 0.5)
                                                    .clamp(12.0, 28.0);
                                                this.apply_preferences_to_ui(true, cx);
                                            }))
                                            .child("A+"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(5.))
                            .child(
                                self.ui
                                    .text("Line Spacing & Editor Width", "行距与编辑宽度"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("prefs-lh-cycle")
                                            .role(gpui_kit::Role::Button)
                                            .aria_label(
                                                self.ui.text("Change line spacing", "切换行距"),
                                            )
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(btn_bg)
                                            .cursor_pointer()
                                            .tab_index(0)
                                            .focus(|s| {
                                                s.bg(theme.accent).text_color(theme.accent_ink)
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prefs.line_height =
                                                    if this.prefs.line_height < 1.5 {
                                                        1.6
                                                    } else if this.prefs.line_height < 1.75 {
                                                        1.8
                                                    } else {
                                                        1.4
                                                    };
                                                this.apply_preferences_to_ui(true, cx);
                                            }))
                                            .child(format!(
                                                "{} {:.1}x",
                                                self.ui.text("Line", "行距"),
                                                self.prefs.line_height
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("prefs-width-cycle")
                                            .role(gpui_kit::Role::Button)
                                            .aria_label(self.ui.text("Editor width", "编辑宽度"))
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(btn_bg)
                                            .cursor_pointer()
                                            .tab_index(0)
                                            .focus(|s| {
                                                s.bg(theme.accent).text_color(theme.accent_ink)
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prefs.editor_width_px =
                                                    if this.prefs.editor_width_px < 660.0 {
                                                        680.0
                                                    } else if this.prefs.editor_width_px < 780.0 {
                                                        800.0
                                                    } else {
                                                        600.0
                                                    };
                                                this.apply_preferences_to_ui(true, cx);
                                            }))
                                            .child(format!(
                                                "{} {:.0}px",
                                                self.ui.text("Width", "宽度"),
                                                self.prefs.editor_width_px
                                            )),
                                    ),
                            ),
                    );
            }
            PrefsTab::Markdown => {
                let toggle_row = |id: &'static str,
                                  label: &'static str,
                                  desc: &'static str,
                                  enabled: bool,
                                  field_idx: u8| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .flex_1()
                                .child(div().child(label))
                                .child(div().text_color(muted).child(desc)),
                        )
                        .child(
                            div()
                                .id(id)
                                .role(gpui_kit::Role::Button)
                                .flex_shrink_0()
                                .aria_label(label)
                                .px(px(10.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(if enabled { active_bg } else { btn_bg })
                                .text_color(if enabled {
                                    theme.active_selection_fg
                                } else {
                                    fg
                                })
                                .cursor_pointer()
                                .tab_index(0)
                                .focus(|s| s.bg(theme.accent).text_color(theme.accent_ink))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    match field_idx {
                                        0 => {
                                            this.prefs.continuous_mode =
                                                !this.prefs.continuous_mode;
                                        }
                                        1 => {
                                            this.prefs.show_math_image_preview =
                                                !this.prefs.show_math_image_preview;
                                        }
                                        2 => {
                                            this.prefs.smart_list_continuation =
                                                !this.prefs.smart_list_continuation;
                                        }
                                        3 => {
                                            this.prefs.auto_pair_brackets =
                                                !this.prefs.auto_pair_brackets;
                                        }
                                        _ => {}
                                    }
                                    this.apply_preferences_to_ui(true, cx);
                                }))
                                .child(if enabled {
                                    self.ui.text("On", "开")
                                } else {
                                    self.ui.text("Off", "关")
                                }),
                        )
                };

                body = body
                    .child(toggle_row(
                        "prefs-md-continuous",
                        self.ui.text("Continuous Group Stream", "连续阅读"),
                        self.ui.text(
                            "Seamlessly scroll and transition between notes in the same group",
                            "滚动或使用方向键切换同组笔记",
                        ),
                        self.prefs.continuous_mode,
                        0,
                    ))
                    .child(toggle_row(
                        "prefs-md-preview",
                        self.ui.text("Live Previews", "实时预览"),
                        self.ui.text(
                            "Preview equations, images and Mermaid diagrams outside the edit range",
                            "在编辑范围外预览公式、图片和 Mermaid 图表",
                        ),
                        self.prefs.show_math_image_preview,
                        1,
                    ))
                    .child(toggle_row(
                        "prefs-md-lists",
                        self.ui.text("Smart List Continuation", "智能列表续行"),
                        self.ui.text(
                            "Automatically continue bullet and numbered lists on Enter",
                            "按回车键继续项目符号或编号列表",
                        ),
                        self.prefs.smart_list_continuation,
                        2,
                    ))
                    .child(toggle_row(
                        "prefs-md-pairs",
                        self.ui.text("Auto-Pair Code Brackets", "代码括号配对"),
                        self.ui.text(
                            "Automatically close (), [], {} and quotes inside fenced code blocks",
                            "在代码块内自动补全括号和引号",
                        ),
                        self.prefs.auto_pair_brackets,
                        3,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt(px(6.0))
                            .border_t_1()
                            .border_color(hairline)
                            .child(self.ui.text("Tab Indentation Width", "制表符缩进"))
                            .child(
                                div()
                                    .id("prefs-md-tabwidth")
                                    .role(gpui_kit::Role::Button)
                                    .aria_label(self.ui.text("Indentation", "调整缩进"))
                                    .px(px(10.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .bg(btn_bg)
                                    .cursor_pointer()
                                    .tab_index(0)
                                    .focus(|s| s.bg(theme.accent).text_color(theme.accent_ink))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.prefs.tab_width =
                                            if this.prefs.tab_width == 2 { 4 } else { 2 };
                                        this.apply_preferences_to_ui(true, cx);
                                    }))
                                    .child(format!(
                                        "{} {}",
                                        self.prefs.tab_width,
                                        self.ui.text("spaces", "空格")
                                    )),
                            ),
                    );
            }
        }

        root = root.child(
            div()
                .tab_group()
                .id("floating-preferences")
                .role(gpui_kit::Role::Dialog)
                .aria_label(self.ui.text("Preferences", "偏好设置"))
                .absolute()
                .top(px(top))
                .left(px(modal_left))
                .w(px(modal_w))
                .max_h(px(available))
                .overflow_y_scroll()
                .p(px(padding))
                .rounded(px(10.0))
                .bg(theme.bg_popover)
                .border_1()
                .border_color(theme.border_popover)
                .shadow_md()
                .occlude()
                .flex()
                .flex_col()
                .gap(px(gap))
                .text_xs()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_scroll(|_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_sm()
                                .child(self.command_label(Cmd::Prefs, cx)),
                        )
                        .child(
                            div()
                                .id("btn-prefs-close")
                                .role(gpui_kit::Role::Button)
                                .aria_label(self.ui.text("Close preferences", "关闭偏好设置"))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .text_color(muted)
                                .cursor_pointer()
                                .tab_index(0)
                                .focus(|s| s.bg(theme.accent).text_color(theme.accent_ink))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.leave_overlay(window, cx);
                                }))
                                .child("✕"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .pb(px(6.0))
                        .border_b_1()
                        .border_color(hairline)
                        .flex_wrap()
                        .child(tab_btn(
                            "prefs-tab-general",
                            self.ui.text("General & Vault", "通用与文库"),
                            PrefsTab::General,
                        ))
                        .child(tab_btn(
                            "prefs-tab-fonts",
                            self.ui.text("Fonts & Theme", "字体与主题"),
                            PrefsTab::FontsTheme,
                        ))
                        .child(tab_btn(
                            "prefs-tab-md",
                            self.ui.text("Markdown & Editor", "Markdown 与编辑器"),
                            PrefsTab::Markdown,
                        ))
                        .child(tab_btn(
                            "prefs-tab-sync",
                            self.ui.text("Sync", "同步"),
                            PrefsTab::Sync,
                        ))
                        .child(tab_btn(
                            "prefs-tab-shortcuts",
                            self.ui.text("Shortcuts", "快捷键"),
                            PrefsTab::Shortcuts,
                        )),
                )
                .child(body)
                .when(
                    !self.prefs_notice.is_empty() && self.prefs_tab != PrefsTab::Sync,
                    |el| {
                        el.child(
                            div()
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(hairline)
                                .text_color(muted)
                                .child(self.prefs_notice.clone()),
                        )
                    },
                ),
        );
        root
    }
}
