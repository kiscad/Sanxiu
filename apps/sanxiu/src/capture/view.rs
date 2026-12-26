use super::*;

impl WriterWorkspace {
    pub(crate) fn capture_project_id(&self) -> Option<String> {
        let LibraryFilterView::Group(id) = &self.library_view else {
            return None;
        };
        self.project_layouts
            .values()
            .find(|l| l.is_study && &l.pending_group_id == id)
            .map(|l| l.project_id.0.clone())
    }
    pub(crate) fn capture_project_button(&self, project: String, cx: &mut Context<Self>) -> Row {
        self.cap_btn(
            "topic",
            self.ui.text("Read-only sources  ›", "本项目的只读资料  ›"),
            false,
            cx,
            move |s, w, cx| {
                let project = project.clone();
                s.focus_editor(w, cx);
                s.after_save(w, cx, move |s, w, cx| {
                    s.open_captures(w, cx);
                    if s.overlay == OverlayMode::Capture && s.capture.page == Page::Inbox {
                        s.reset_capture_filter(
                            Filter {
                                view: "all".into(),
                                project,
                                ..Default::default()
                            },
                            w,
                            cx,
                        );
                    }
                })
            },
        )
    }
    fn reset_capture_filter(&mut self, view: Filter, w: &mut Window, cx: &mut Context<Self>) {
        self.capture.view = view;
        self.capture
            .query
            .as_ref()
            .unwrap()
            .update(cx, |i, cx| i.set_value("", w, cx));
        self.reload_captures(cx)
    }
    pub(super) fn capture_field(&self, field: &Entity<InputState>) -> Input {
        let t = self.theme();
        Input::new(field)
            .bg(t.bg_dashboard)
            .text_color(t.fg_primary)
            .border_color(t.hairline)
    }
    pub(crate) fn capture_entry(&self, cx: &mut Context<Self>) -> Row {
        let theme = self.theme();
        let label = self.ui.text("Research inbox", "资料采集");
        div()
            .id("cap-entry")
            .debug_selector(|| "cap-entry".into())
            .role(gpui_kit::Role::TreeItem)
            .aria_label(label)
            .tab_index(0)
            .focus_visible(|d| {
                d.bg(theme.active_selection_bg)
                    .text_color(theme.active_selection_fg)
            })
            .w_full()
            .min_h(px(32.))
            .flex_shrink_0()
            .rounded(px(6.))
            .px(px(8.))
            .py(px(4.))
            .bg(theme.bg_library)
            .text_color(theme.fg_primary)
            .cursor_pointer()
            .hover(move |d| d.bg(theme.bg_button_hover))
            .flex()
            .items_center()
            .gap(px(9.))
            .child(
                gpui_kit::svg()
                    .path("icons/inbox.svg")
                    .size(px(15.))
                    .text_color(theme.fg_secondary),
            )
            .child(div().min_w_0().flex_1().truncate().child(label))
            .on_click(cx.listener(|s, _, w, cx| {
                s.focus_editor(w, cx);
                s.after_save(w, cx, Self::open_captures);
            }))
    }
    pub(super) fn cap_btn(
        &self,
        id: impl Into<String>,
        label: impl Into<String>,
        active: bool,
        cx: &mut Context<Self>,
        cb: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Row {
        let theme = self.theme();
        let id = format!("cap-{}", id.into());
        let label = label.into();
        div()
            .id(gpui_kit::ElementId::Name(id.clone().into()))
            .debug_selector(move || id.clone())
            .role(gpui_kit::Role::Button)
            .aria_label(label.clone())
            .tab_index(0)
            .focus_visible(|d| {
                d.bg(theme.active_selection_bg)
                    .text_color(theme.active_selection_fg)
            })
            .cursor_pointer()
            .flex_shrink_0()
            .rounded(px(6.))
            .text_xs()
            .px(px(10.))
            .py(px(6.))
            .bg(if active {
                theme.accent
            } else {
                theme.bg_button
            })
            .text_color(if active {
                theme.accent_ink
            } else {
                theme.fg_primary
            })
            .hover(move |d| d.bg(theme.bg_button_hover).text_color(theme.fg_heading))
            .child(label)
            .on_click(cx.listener(move |s, _, w, cx| {
                if s.overlay == OverlayMode::Capture {
                    if s.has_child(cx)
                        || s.waiting_for_save
                        || matches!(
                            s.capture.page,
                            Page::Collect | Page::Compose | Page::Details
                        ) && s.capture.writing
                    {
                        return;
                    }
                    w.focus(&s.shell_focus, cx);
                }
                cb(s, w, cx)
            }))
    }
    pub(crate) fn render_capture(&self, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme();
        let p = &self.capture;
        if let Some(path) = &p.fullscreen_image {
            return div()
                .id("read-image")
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .p(px(12.))
                .child(self.cap_btn(
                    "hide-image",
                    "返回原文   Esc",
                    false,
                    cx,
                    Self::capture_back,
                ))
                .child(
                    div().flex_1().min_h_0().w_full().child(
                        gpui_kit::img(path.clone())
                            .image_cache(p.image_cache.as_ref().unwrap())
                            .size_full()
                            .object_fit(gpui_kit::ObjectFit::Contain),
                    ),
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.capture.fullscreen_image = None;
                    cx.notify()
                }))
                .into_any_element();
        }
        let mut root = div().flex_1().min_h_0().flex().flex_col().bg(t.bg_editor);
        if p.page != Page::Read || !p.immersive {
            let mut top = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(7.))
                .p(px(10.))
                .bg(t.bg_toolbar)
                .border_b_1()
                .border_color(t.hairline)
                .child(self.cap_btn(
                    "back",
                    match p.page {
                        Page::Inbox => "‹   笔记",
                        Page::Read if p.launched_from_note => "‹   返回笔记",
                        Page::Details | Page::Notes => "‹   返回原文",
                        Page::Compose => "‹   取消",
                        _ => "‹   收件箱",
                    },
                    false,
                    cx,
                    Self::capture_back,
                ));
            if p.page == Page::Inbox {
                let bound = p.bound;
                top = top
                    .child(
                        div()
                            .ml(px(6.))
                            .text_sm()
                            .text_color(t.fg_heading)
                            .child("资料采集"),
                    )
                    .child(div().flex_1())
                    .child(self.cap_btn(
                        "bind",
                        if bound {
                            "断开浏览器"
                        } else {
                            "绑定浏览器"
                        },
                        false,
                        cx,
                        move |s, _, cx| {
                            let res = if bound {
                                bridge::unbind(&s.data_root)
                            } else {
                                bridge::bind(&s.data_root)
                            };
                            s.capture.bound = bridge::bound(&s.data_root);
                            s.capture.status = match res {
                                Ok(()) if bound => "已断开 · 本机资料保留".into(),
                                Ok(()) => {
                                    "已将本库设为浏览器剪藏目标 · 需安装扩展与本机宿主".into()
                                }
                                Err(e) => e.to_string(),
                            };
                            cx.notify()
                        },
                    ))
                    .child(self.cap_btn("thread", "分帖录入", false, cx, Self::start_discussion))
                    .child(self.cap_btn("collect", "＋ 收集资料", true, cx, Self::collect_form));
            } else if p.page == Page::Compose {
                top = top
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(
                        if p.current.is_some() {
                            "补录阅读版  ·  保留原版与引文"
                        } else {
                            "分帖录入"
                        },
                    ))
                    .child(self.cap_btn(
                        "save-draft",
                        "保存到本机   Ctrl+Enter",
                        true,
                        cx,
                        Self::save_composer,
                    ));
            } else if p.page == Page::Read
                && let Some(a) = &p.current
            {
                let state = a.summary.state == "read";
                top = top
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(short(&a.summary.title, 70)),
                    )
                    .child(self.cap_btn(
                        "read",
                        if state { "已读 ✓" } else { "标为已读" },
                        state,
                        cx,
                        move |s, w, cx| {
                            s.modify_capture(w, cx, move |db, a| {
                                db.set_progress_at(
                                    &a.source_id,
                                    &a.revision_id,
                                    if state { "unread" } else { "read" },
                                    0,
                                    0,
                                )
                            });
                            s.capture.keep_unread = state
                        },
                    ))
                    .child(self.cap_btn("smaller", "A−", false, cx, |s, _, cx| {
                        s.capture.maintain_position();
                        s.capture.size = (s.capture.size - 2.).max(14.);
                        cx.notify()
                    }))
                    .child(self.cap_btn("larger", "A＋", false, cx, |s, _, cx| {
                        s.capture.maintain_position();
                        s.capture.size = (s.capture.size + 2.).min(34.);
                        cx.notify()
                    }))
                    .child(self.cap_btn(
                        "width",
                        if p.large { "窄栏" } else { "宽栏" },
                        false,
                        cx,
                        |s, _, cx| {
                            s.capture.maintain_position();
                            s.capture.large = !s.capture.large;
                            cx.notify()
                        },
                    ))
                    .child(self.cap_btn("focus", "沉浸", false, cx, |s, _, cx| {
                        s.capture.immersive = true;
                        cx.notify()
                    }));
                if w.viewport_size().width >= px(840.) {
                    top =
                        top.child(self.cap_btn("split", "对照笔记", p.split, cx, |s, _, cx| {
                            s.capture.maintain_position();
                            s.capture.split = !s.capture.split;
                            cx.notify()
                        }))
                }
                top = top.child(self.cap_btn("info", "大纲与整理", false, cx, |s, w, cx| {
                    s.after_save(w, cx, Self::show_capture_details)
                }));
            }
            root = root.child(top);
        } else if let Some(a) = &p.current {
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(18.))
                    .py(px(4.))
                    .text_xs()
                    .text_color(t.fg_secondary)
                    .child(scope(&a.summary))
                    .child(self.cap_btn(
                        "leave-focus",
                        "退出沉浸   Esc",
                        false,
                        cx,
                        Self::capture_back,
                    )),
            );
        }
        if !p.status.is_empty() {
            root = root.child(
                div()
                    .bg(t.bg_dashboard)
                    .px(px(16.))
                    .py(px(7.))
                    .text_sm()
                    .text_color(t.fg_secondary)
                    .child(p.status.clone()),
            )
        }
        root.child(match p.page {
            Page::Inbox => self.render_inbox(cx),
            Page::Collect => self.render_collect(cx),
            Page::Compose => self.render_composer(cx),
            Page::Read => self.render_reader(w, cx),
            Page::Details => self.capture_details(cx),
            Page::Notes => self.capture_notes(cx),
        })
        .into_any_element()
    }
    fn render_inbox(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme();
        let p = &self.capture;
        let mut panel = div()
            .size_full()
            .flex()
            .flex_col()
            .max_w(px(990.))
            .px(px(20.))
            .py(px(12.))
            .gap(px(10.))
            .child(self.capture_field(p.query.as_ref().unwrap()));
        let mut filter = div().flex().flex_wrap().gap(px(6.));
        for (tag, name) in [
            ("", "收件箱"),
            ("unread", "未读"),
            ("reading", "在读"),
            ("read", "已读"),
            ("incomplete", "待补全"),
            ("link", "仅链接"),
            ("archived", "已归档"),
            ("all", "全部"),
            ("trash", "废纸篓"),
        ] {
            filter = filter.child(self.cap_btn(
                format!("view-{tag}"),
                name,
                p.view.view == tag,
                cx,
                move |s, _, cx| {
                    s.capture.view.view = tag.into();
                    s.capture.view.offset = 0;
                    s.reload_captures(cx)
                },
            ))
        }
        panel = panel.child(filter);
        let mut platforms = div().flex().flex_wrap().items_center().gap(px(6.));
        for (tag, name) in [
            ("", "所有来源"),
            ("web", "网页"),
            ("x", "X"),
            ("weibo", "微博"),
            ("substack", "Substack"),
        ] {
            platforms = platforms.child(self.cap_btn(
                format!("platform-{tag}"),
                name,
                p.view.platform == tag,
                cx,
                move |s, _, cx| {
                    s.capture.view.platform = tag.into();
                    s.capture.view.offset = 0;
                    s.reload_captures(cx)
                },
            ))
        }
        if !p.projects.is_empty() {
            let name = p
                .projects
                .iter()
                .find(|x| x.0 == p.view.project)
                .map_or("全部项目", |x| x.1.as_str());
            platforms = platforms.child(self.cap_btn(
                "next-project",
                format!("{}  ›", short(name, 16)),
                !p.view.project.is_empty(),
                cx,
                |s, _, cx| {
                    let p = &mut s.capture;
                    let next = p
                        .projects
                        .iter()
                        .position(|x| x.0 == p.view.project)
                        .map_or(0, |n| n + 1);
                    p.view.project = p
                        .projects
                        .get(next)
                        .map(|x| x.0.clone())
                        .unwrap_or_default();
                    p.view.offset = 0;
                    s.reload_captures(cx)
                },
            ))
        }
        platforms = platforms.child(div().flex_1());
        if p.filtered() {
            platforms =
                platforms.child(self.cap_btn("reset", "清空筛选", false, cx, |s, w, cx| {
                    s.reset_capture_filter(Filter::default(), w, cx)
                }));
        } else if !p.loading
            && let Some(r) = &p.resume
        {
            platforms = platforms.child(self.cap_btn(
                "resume",
                format!("继续阅读 · {}", short(&r.title, 12)),
                false,
                cx,
                |s, w, cx| {
                    if let Some(row) = s.capture.resume.clone() {
                        s.read_capture(&row.source_id, Some(row.revision_id), vec![], w, cx)
                    }
                },
            ));
        }
        panel = panel.child(platforms.child(self.cap_btn(
            "versions",
            "含历史版本",
            p.view.history,
            cx,
            |s, _, cx| {
                s.capture.view.history = !s.capture.view.history;
                s.capture.view.offset = 0;
                s.reload_captures(cx)
            },
        )));
        let mut list = div()
            .id("reading-inbox")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&p.list);
        if p.rows.is_empty() || p.loading {
            let (title, hint) = if p.loading {
                ("正在查找…", "")
            } else if p.view.query.is_empty()
                && p.view.view.is_empty()
                && p.view.platform.is_empty()
                && p.view.project.is_empty()
            {
                (
                    "把值得再读的内容放在这里",
                    "点击「收集资料」粘贴原文、选段或链接。也可绑定浏览器，一键收藏。",
                )
            } else {
                (
                    "没有匹配的资料",
                    "换个关键词，或试试「全部」与「含历史版本」。",
                )
            };
            list = list.child(
                div()
                    .p(px(46.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(div().text_xl().child(title))
                    .child(div().text_sm().text_color(t.fg_secondary).child(hint)),
            )
        } else {
            for (i, r) in p.rows.iter().enumerate() {
                let state = match r.state.as_str() {
                    "reading" => "在读",
                    "read" => "已读",
                    _ => "未读",
                };
                let desc = format!(
                    "{}   ·   {}   ·   {}   ·   {}{}",
                    platform(&r.platform),
                    if r.author.is_empty() {
                        "作者未记录"
                    } else {
                        &r.author
                    },
                    history::timestamp(r.saved_at),
                    state,
                    if r.archived { "   ·   已归档" } else { "" }
                );
                list = list.child(
                    div()
                        .id(("cap-row", i))
                        .debug_selector(move || format!("cap-row-{i}"))
                        .role(gpui_kit::Role::Button)
                        .aria_label(short(&r.title, 80))
                        .cursor_pointer()
                        .border_b_1()
                        .border_color(t.hairline)
                        .p(px(14.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .when(i == p.selected, |d| d.bg(t.inactive_sheet_bg))
                        .hover(|d| d.bg(t.bg_button_hover))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(t.fg_heading)
                                        .text_lg()
                                        .child(short(&r.title, 160)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(if r.scope == "full" && r.missing_images == 0 {
                                            t.success
                                        } else {
                                            t.warning
                                        })
                                        .child(if r.versions > 1 {
                                            format!("{}   ·   {} 个版本", scope(r), r.versions)
                                        } else {
                                            scope(r)
                                        }),
                                ),
                        )
                        .child(div().text_sm().truncate().child(short(
                            if r.preview.is_empty() {
                                &r.url
                            } else {
                                &r.preview
                            },
                            180,
                        )))
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(t.fg_secondary)
                                .child(desc),
                        )
                        .when(!r.note.is_empty(), |d| {
                            d.child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .text_color(t.accent)
                                    .child(short(&r.note, 120)),
                            )
                        })
                        .on_click(cx.listener(move |s, _, w, cx| s.select_capture(i, w, cx))),
                )
            }
        }
        let mut bottom = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .text_color(t.fg_secondary)
            .child(format!(
                "本机资料   ·   第 {} 页   ·   {} 项",
                1 + p.view.offset / PAGE_SIZE,
                p.rows.len()
            ))
            .child(div().flex_1());
        for (name, next) in [("上一页", false), ("下一页", true)] {
            if if next { p.has_next } else { p.view.offset > 0 } {
                bottom = bottom.child(self.cap_btn(name, name, false, cx, move |s, _, cx| {
                    s.capture.view.offset = if next {
                        s.capture.view.offset + PAGE_SIZE
                    } else {
                        s.capture.view.offset.saturating_sub(PAGE_SIZE)
                    };
                    s.reload_captures(cx)
                }))
            }
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .justify_center()
            .child(panel.child(list).child(bottom))
            .into_any_element()
    }
}
