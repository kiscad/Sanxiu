use super::*;
use std::io::Read;
impl WriterWorkspace {
    pub(super) fn show_capture_details(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.capture_progress();
        let p = &mut self.capture;
        p.page = Page::Details;
        p.confirm = None;
        p.backlinks = None;
        p.related.clear();
        p.suggestions.clear();
        w.focus(&self.shell_focus, cx);
        let captures = p.db();
        let id = p.article().summary.source_id.clone();
        let repo = LibraryRepository::read_only(self.repo.db_path());
        let seq = p.sequence;
        let generation = self.generation;
        let job = cx.background_spawn(async move {
            let ids = captures.citations(&id)?.into_iter().map(|a| a.id).collect();
            let links = repo.citation_backlinks(&ids)?;
            Ok::<_, StoreError>((links, captures.related(&id)?, captures.suggestions(&id)?))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                let p = &mut s.capture;
                if generation != s.generation || seq != p.sequence || p.page != Page::Details {
                    return;
                }
                match result {
                    Ok((links, related, suggestions)) => {
                        p.backlinks = Some(links);
                        p.related = related;
                        p.suggestions = suggestions
                    }
                    Err(e) => p.status = format!("无法核对引用 · {e}"),
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }

    pub(super) fn modify_capture(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&CaptureStore, &Summary) -> Result<(), StoreError>,
    ) {
        let a = self.capture.article();
        let r = &a.summary;
        match action(&self.capture.db(), r) {
            Ok(()) => {
                self.invalidate_quick_open();
                let scroll = self.capture.scroll.clone();
                self.capture.page = Page::Details;
                self.read_capture(
                    &r.source_id,
                    Some(r.revision_id.clone()),
                    self.capture.selection.clone(),
                    w,
                    cx,
                );
                self.capture.scroll = scroll
            }
            Err(e) => self.capture.status = e.to_string(),
        }
        cx.notify()
    }
    pub(super) fn attach_capture_url(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let p = &mut self.capture;
        if p.writing || p.page != Page::Details || self.sync.busy() {
            p.status = "请等待当前保存或同步完成，再补充出处".into();
            cx.notify();
            return;
        }
        let a = p.article();
        if a.summary.trashed || !a.summary.url.is_empty() {
            return;
        }
        let field = p.source_url.as_ref().unwrap();
        let address = field.read(cx).value().trim().to_string();
        if address.is_empty() {
            p.status = "请填写已核对的原文网址".into();
            w.focus(&field.read(cx).focus_handle(cx), cx);
            cx.notify();
            return;
        }
        p.writing = true;
        p.status = "正在核对出处与本机原件…".into();
        let db = p.db();
        let seq = p.sequence;
        let generation = self.generation;
        let id = event_id();
        w.focus(&self.shell_focus, cx);
        let job = cx.background_spawn(async move {
            db.attach_url(&a.summary.source_id, &a.summary.revision_id, &address, &id)
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = job.await;
            let _ = cx.update(|w, cx| {
                this.update(cx, |s, cx| {
                    if s.generation != generation {
                        return;
                    }
                    s.capture.writing = false;
                    s.invalidate_quick_open();
                    if seq != s.capture.sequence || s.capture.page != Page::Details {
                        return;
                    }
                    match result {
                        Ok(r) => {
                            s.capture.last_event = Some(r.request_id);
                            s.read_capture(&r.source_id, Some(r.revision_id), vec![], w, cx);
                            s.capture.status = "已补充出处 · 原版及其旧引文仍保留".into();
                        }
                        Err(e) => s.capture.status = format!("未补充出处 · {e}"),
                    }
                    cx.notify()
                })
            });
        })
        .detach();
        cx.notify()
    }
    pub(super) fn replace_image(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择本机图片".into()),
        });
        let db = self.capture.db();
        let generation = self.generation;
        let seq = self.capture.sequence;
        let request = self.capture.article().summary.request_id.clone();
        cx.spawn_in(w, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            if !this
                .update(cx, |s, _| {
                    if s.generation != generation
                        || s.capture.sequence != seq
                        || s.capture.writing
                        || s.sync.busy()
                    {
                        return false;
                    }
                    s.capture.writing = true;
                    true
                })
                .unwrap_or(false)
            {
                return;
            }
            let job = cx
                .background_spawn(async move {
                    if !path.symlink_metadata()?.is_file() {
                        return Err(StoreError::IntegrityFailed("请选择普通图片文件".into()));
                    }
                    let mut data = vec![];
                    std::fs::File::open(path)?
                        .take((12 << 20) + 1)
                        .read_to_end(&mut data)?;
                    db.complete_images(&request, &[(index, data)])
                })
                .await;
            let _ = cx.update(|w, cx| {
                this.update(cx, |s, cx| {
                    if generation != s.generation {
                        return;
                    }
                    s.capture.writing = false;
                    s.invalidate_quick_open();
                    if seq != s.capture.sequence {
                        return;
                    }
                    match job {
                        Ok(r) => {
                            s.read_capture(&r.source_id, Some(r.revision_id), vec![], w, cx);
                            s.capture.status = "图片已补全 · 原版本仍保留".into()
                        }
                        Err(e) => s.capture.status = format!("未补图 · {e}"),
                    }
                    cx.notify()
                })
            });
        })
        .detach()
    }
    fn export_capture(&mut self, cx: &mut Context<Self>) {
        let selected = cx.prompt_for_new_path(
            self.data_root.parent().unwrap_or(&self.data_root),
            Some("Sanxiu Article"),
        );
        let db = self.capture.db();
        let a = self.capture.article();
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = selected.await else {
                return;
            };
            let result = cx
                .background_spawn(async move {
                    command::export(&db, &a, &path).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if generation == s.generation {
                    s.capture.status = match result {
                        Ok(()) => "已导出此版本的正文及图片，不含标注和短评".into(),
                        Err(e) => e,
                    };
                    cx.notify()
                }
            });
        })
        .detach();
    }
    fn discard_capture(&mut self, purge: bool, w: &mut Window, cx: &mut Context<Self>) {
        let a = self.capture.article();
        let db = self.capture.db();
        let id = &a.summary.source_id;
        let res = if purge {
            db.purge(id)
        } else {
            db.set_trashed(id, !a.summary.trashed)
        };
        if let Err(e) = res {
            self.capture.status = e.to_string()
        } else {
            if purge {
                self.navigation.recent_captures.retain(|old| old != id);
            }
            self.invalidate_quick_open();
            self.capture.launched_from_note = false;
            self.capture.page = Page::Read;
            self.capture.current = None;
            self.capture_back(w, cx);
            self.capture.status = if purge {
                "已清除本机原件 · 既有备份不变"
            } else if a.summary.trashed {
                "已恢复资料"
            } else {
                "已移入资料废纸篓，可在收件箱恢复"
            }
            .into()
        }
        cx.notify()
    }
    pub(super) fn capture_details(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme();
        let p = &self.capture;
        let a = p.article();
        let r = &a.summary;
        let mut page = div()
            .id("capture-details")
            .size_full()
            .max_w(px(840.))
            .p(px(19.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_xl().child(short(&r.title, 110)))
            .child(div().text_sm().text_color(t.fg_secondary).child(format!(
                "{}    ·    {}    ·    {} 版本    ·    {} 条标注    ·    {} 篇引用笔记",
                platform(&r.platform),
                scope(r),
                p.versions.len(),
                p.marks.len(),
                p.backlinks.as_ref().map_or_else(||"…".to_string(),|v|v.len().to_string())
            )));
        let mut actions = div().flex().flex_wrap().gap(px(8.));
        if r.trashed {
            actions=actions.child(self.cap_btn("restore","恢复",true,cx,|s,w,cx|s.discard_capture(false,w,cx)))
              .child(self.cap_btn("purge",if p.confirm==Some("purge"){"确认清除全部版本"}else{"永久清除…"},false,cx,|s,w,cx|{
                let Some(links)=&s.capture.backlinks else{return};
                if s.capture.confirm==Some("purge"){
                    s.discard_capture(true,w,cx)
                }else{
                    s.capture.confirm=Some("purge");
                    let marks=s.capture.marks.len();
                    let notes=links.len();
                    s.capture.status=format!(
                        "将删除全部版本和 {marks} 条标注，{notes} 篇笔记将无法回跳。备份和笔记引文仍保留。"
                    );
                    cx.notify()
                }
              }).text_color(t.danger));
        } else {
            actions = actions
                .child(self.cap_btn(
                    "archive",
                    if r.archived { "取消归档" } else { "归档" },
                    false,
                    cx,
                    |s, w, cx| {
                        s.modify_capture(w, cx, |db, r| db.set_archived(&r.source_id, !r.archived))
                    },
                ))
                .child(self.cap_btn("trash", "移入废纸篓", false, cx, |s, w, cx| {
                    s.discard_capture(false, w, cx)
                }))
                .child(self.cap_btn(
                    "export",
                    "导出本版与图片…",
                    false,
                    cx,
                    |s, _, cx| s.export_capture(cx),
                ));
            if p.last_event.as_ref() == Some(&r.request_id) {
                actions = actions.child(self.cap_btn(
                    "undo",
                    "撤销这次收藏",
                    false,
                    cx,
                    |s, w, cx| {
                        let id = s.capture.last_event.clone().unwrap();
                        match s.capture.db().undo(&id) {
                            Ok(()) => {
                                s.capture.last_event = None;
                                s.capture.current = None;
                                s.capture.page = Page::Read;
                                s.capture_back(w, cx);
                                s.invalidate_quick_open();
                                s.capture.status = "已撤销这次收藏".into()
                            }
                            Err(e) => s.capture.status = e.to_string(),
                        }
                        cx.notify()
                    },
                ))
            }
            page = page.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.capture_field(p.rename.as_ref().unwrap())),
                    )
                    .child(self.cap_btn("rename", "改显示标题", false, cx, |s, w, cx| {
                        let name = s
                            .capture
                            .rename
                            .as_ref()
                            .unwrap()
                            .read(cx)
                            .value()
                            .to_string();
                        if !name.trim().is_empty() {
                            s.modify_capture(w, cx, |db, r| db.rename(&r.source_id, &name))
                        }
                    })),
            );
        }
        if !r.trashed
            && r.url.is_empty()
            && !p
                .versions
                .iter()
                .any(|v| !v.url.is_empty() && !v.request_id.is_empty())
        {
            page = page
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.capture_field(p.source_url.as_ref().unwrap())),
                        )
                        .child(self.cap_btn(
                            "source-url",
                            "补充出处",
                            false,
                            cx,
                            Self::attach_capture_url,
                        )),
                )
                .child(div().text_xs().text_color(t.fg_secondary).child(
                    "核对后保存为新版本。以后收藏同一地址会归到这条资料，旧引文仍指向原版。",
                ));
        }
        page = page.child(actions);
        if !p.projects.is_empty() && !r.trashed {
            let mut projects = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .text_sm()
                .child("学习项目   ");
            for (index, (id, name)) in p.projects.iter().enumerate() {
                let yes = a.projects.contains(id);
                let id = id.clone();
                projects = projects.child(self.cap_btn(
                    format!("project-{index}"),
                    short(name, 28),
                    yes,
                    cx,
                    move |s, w, cx| {
                        s.modify_capture(w, cx, |db, r| db.set_project(&r.source_id, &id, !yes))
                    },
                ))
            }
            page = page.child(projects)
        }
        let section = |name: &'static str| {
            div()
                .flex_shrink_0()
                .pt(px(12.))
                .text_sm()
                .text_color(t.fg_secondary)
                .child(name)
        };
        if let Some(links) = &p.backlinks
            && !links.is_empty()
        {
            page = page.child(section("引用此资料的笔记"));
            for (i, dest) in links.iter().enumerate() {
                let link = dest.link.clone();
                page = page.child(
                    self.cap_btn(
                        format!("backlink-{i}"),
                        short(dest.title.as_deref().unwrap_or("无标题笔记"), 90),
                        false,
                        cx,
                        move |s, w, cx| {
                            if s.repo.resolve_note_link(&link).is_err() {
                                s.capture.status = "笔记已不存在".into();
                                cx.notify();
                                return;
                            }
                            s.leave_overlay(w, cx);
                            s.open_sheet(link.id.clone(), cx);
                            s.focus_editor(w, cx)
                        },
                    )
                    .truncate(),
                )
            }
        }
        for (active, rows) in [(true, &p.related), (false, &p.suggestions)] {
            if rows.is_empty() || r.trashed {
                continue;
            }
            page = page.child(section(if active {
                "相关资料"
            } else {
                "标题相同的资料   ·   关联后仍各自保留原文和版本"
            }));
            for (i, item) in rows.iter().enumerate() {
                let id = item.source_id.clone();
                let other = id.clone();
                let label = format!(
                    "{}    {}    {}    {}",
                    short(&item.title, 26),
                    short(&item.author, 16),
                    short(&item.url, 46),
                    history::timestamp(item.saved_at)
                );
                page = page.child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .gap(px(6.))
                        .child(
                            self.cap_btn(
                                format!("go-{active}-{i}"),
                                label,
                                false,
                                cx,
                                move |s, w, cx| s.read_capture(&id, None, vec![], w, cx),
                            )
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                        )
                        .child(self.cap_btn(
                            format!("relate-{active}-{i}"),
                            if active { "取消关联" } else { "关联" },
                            false,
                            cx,
                            move |s, w, cx| {
                                let p = &s.capture;
                                match p.db().set_related(
                                    &p.article().summary.source_id,
                                    &other,
                                    !active,
                                ) {
                                    Ok(()) => s.show_capture_details(w, cx),
                                    Err(e) => {
                                        s.capture.status = e.to_string();
                                        cx.notify()
                                    }
                                }
                            },
                        )),
                )
            }
        }
        page = page.child(section("已存版本"));
        for (i, v) in p.versions.iter().enumerate() {
            let v = v.clone();
            page = page.child(
                self.cap_btn(
                    format!("version-{i}"),
                    format!(
                        "第 {} 版     ·     {}     ·     {}     ·     {}",
                        p.versions.len() - i,
                        history::timestamp(v.saved_at),
                        scope(&v),
                        short(&v.preview, 52)
                    ),
                    v.revision_id == r.revision_id,
                    cx,
                    move |s, w, cx| {
                        s.read_capture(&v.source_id, Some(v.revision_id.clone()), vec![], w, cx)
                    },
                )
                .truncate(),
            )
        }
        if !p.marks.is_empty() {
            page = page.child(section("划线与短评   ·   点击回到标注时的版本"))
        }
        for (i, m) in p.marks.iter().enumerate() {
            let m = m.clone();
            let key = m.id.clone();
            page = page.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .child(
                        self.cap_btn(
                            format!("mark-{i}"),
                            format!("{}    {}", short(&m.quote, 48), short(&m.comment, 42)),
                            false,
                            cx,
                            move |s, w, cx| {
                                s.read_capture(
                                    &m.source_id,
                                    Some(m.revision_id.clone()),
                                    m.ranges.clone(),
                                    w,
                                    cx,
                                )
                            },
                        )
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                    )
                    .child(self.cap_btn(
                        format!("unmark-{i}"),
                        "移除划线",
                        false,
                        cx,
                        move |s, _, cx| {
                            match s.capture.db().remove_mark(&key) {
                                Ok(()) => {
                                    s.capture.marks.retain(|a| a.id != key);
                                    s.invalidate_quick_open()
                                }
                                Err(e) => s.capture.status = e.to_string(),
                            }
                            cx.notify()
                        },
                    )),
            )
        }
        let mut first = true;
        for (i, b) in a
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| matches!(b.kind.as_str(), "heading" | "post" | "footnote"))
        {
            if first {
                page = page.child(section("大纲与脚注"));
                first = false
            }
            let prefix = match b.kind.as_str() {
                "post" => format!("{} · {}  ", reader::relation(&b.relation), b.author),
                "footnote" => "脚注   ".into(),
                _ => "   ".repeat(b.level.saturating_sub(1).min(5) as usize),
            };
            page = page.child(
                self.cap_btn(
                    format!("heading-{i}"),
                    format!("{prefix}{}", short(&b.text, 70)),
                    false,
                    cx,
                    move |s, w, cx| {
                        s.capture.page = Page::Read;
                        s.capture.filter_author = false;
                        s.capture.jump_from = Some(s.capture.scroll.top_item());
                        s.capture.scroll.scroll_to_top_of_item(i + 1);
                        w.focus(&s.shell_focus, cx);
                        cx.notify()
                    },
                )
                .truncate(),
            )
        }
        if !r.trashed {
            page = page.child(self.cap_btn(
                "supplement-version",
                "以此版本为基础补录…",
                false,
                cx,
                Self::start_discussion,
            ));
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .justify_center()
            .child(page)
            .into_any_element()
    }
}
