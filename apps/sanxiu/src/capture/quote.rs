use super::*;

fn escaped(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if "\\*_[]()!~\x60<>|+^$#={}%".contains(ch) {
            out.push('\\')
        }
        out.push(ch)
    }
    out
}
fn citation_text(a: &Article, anchor: &Anchor) -> String {
    let s = &a.summary;
    let mut lines = vec![];
    let posts = reader::Posts::new(a);
    let mut previous = None;
    for range in &anchor.ranges {
        let b = &a.blocks[range.block];
        let part = &b.text[range.start..range.end];
        let owner = if b.kind == "post" {
            Some(range.block)
        } else {
            posts.get(&b.post_id).map(|(i, _)| i)
        };
        if let Some(i) = owner
            && owner != previous
        {
            let post = &a.blocks[i];
            let by = if post.author.is_empty() {
                "作者未记录"
            } else {
                &post.author
            };
            lines.push(format!(
                "> {} · {}{}",
                escaped(&short(by, 120)),
                reader::relation(&post.relation),
                if post.url.is_empty() || post.url == s.url {
                    String::new()
                } else {
                    format!(" · {}", escaped(&post.url))
                }
            ))
        }
        previous = owner;
        lines.extend(part.split('\n').map(|line| format!("> {}", escaped(line))))
    }
    let mut fields = vec![if inferred_title(a) {
        platform(&s.platform).to_string()
    } else {
        short(&s.title, 180)
    }];
    let (author, date) = attribution(a);
    if !author.is_empty() {
        fields.push(short(&author, 128))
    }
    if !date.is_empty() {
        fields.push(short(&date, 56))
    }
    fields.push(format!("收藏于 {}", history::timestamp(s.saved_at)));
    if !s.url.is_empty() {
        fields.push(s.url.clone())
    }
    format!(
        "\n\n{}\n\n—— {}  [回到原句](writer-local://citation/{})\n\n",
        lines.join("\n"),
        escaped(&fields.join(" · ")),
        anchor.id
    )
}

impl WriterWorkspace {
    pub(crate) fn follow_capture(&mut self, id: &str, w: &mut Window, cx: &mut Context<Self>) {
        let id = id.to_string();
        self.after_save(w, cx, move |s, w, cx| {
            let found = CaptureStore::open_existing(&s.data_root)
                .ok()
                .flatten()
                .and_then(|db| db.resolve(&id).ok());
            let Some((_, anchor)) = found else {
                s.status_banner = concat!(
                    "本机没有可核对的原句 · 可恢复废纸篓中的资料或导入原库资料包。",
                    "笔记中的引文已保留。"
                )
                .into();
                cx.notify();
                return;
            };
            s.open_captures(w, cx);
            if s.overlay == OverlayMode::Capture {
                s.capture.launched_from_note = true;
                s.read_capture(
                    &anchor.source_id,
                    Some(anchor.revision_id),
                    anchor.ranges,
                    w,
                    cx,
                );
            }
        });
    }
    pub(super) fn capture_mark(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let p = &mut self.capture;
        let Some(a) = &p.current else { return };
        if p.selection.is_empty() {
            p.status = "请先拖选一句原文，或双击段落".into();
            cx.notify();
            return;
        }
        let input = p.comment.as_ref().unwrap();
        match p.db().mark(
            &a.summary.revision_id,
            &p.selection,
            input.read(cx).value().as_ref(),
        ) {
            Ok(m) => {
                p.marks.push(m);
                p.status = "已划线 · 可在「大纲与整理」查看".into();
                p.selection.clear();
                input.update(cx, |i, cx| i.set_value("", w, cx));
                self.invalidate_quick_open()
            }
            Err(e) => p.status = e.to_string(),
        }
        w.focus(&self.shell_focus, cx);
        cx.notify()
    }
    pub(super) fn capture_copy(&mut self, cx: &mut Context<Self>) {
        let p = &mut self.capture;
        let Some(a) = p.current.as_ref() else { return };
        let parts: Vec<_> = p
            .selection
            .iter()
            .filter_map(|r| a.blocks.get(r.block)?.text.get(r.start..r.end))
            .collect();
        if !parts.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(parts.join("\n")));
            p.status = "已复制选段".into();
            cx.notify()
        }
    }
    pub(super) fn cite_here(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.capture.current.is_none()
            || self.capture.selection.is_empty()
            || self.has_child(cx)
            || self.waiting_for_save
        {
            return;
        }
        let editor = self.target_editor_session(self.active_editor_pane);
        let Some(target) = attachments::Target::new(self, editor, cx) else {
            self.capture.status = "请先结束输入法预编辑，或选择可写笔记".into();
            cx.notify();
            return;
        };
        if !self.capture.split
            && !self
                .capture
                .target
                .as_ref()
                .is_some_and(|old| old.matches(self, cx))
        {
            self.capture.target = Some(target);
            self.capture.status = "笔记或光标位置已变动，请核对目标并再次引用".into();
            cx.notify();
            return;
        }
        if (target.editor == self.editor_session
            && self.active_sheet_id.as_ref() != Some(&target.editor.read(cx).snapshot.id))
            || self.library_view == LibraryFilterView::Trash
        {
            self.capture.status = "请选择可写笔记".into();
            cx.notify();
            return;
        }
        let db = self.capture.db();
        let a = self.capture.article();
        let anchor = match db.cite(&a.summary.revision_id, &self.capture.selection) {
            Ok(a) => a,
            Err(e) => {
                self.capture.status = e.to_string();
                cx.notify();
                return;
            }
        };
        let text = citation_text(&a, &anchor);
        let ok = target.editor.update(cx, |e, cx| {
            let previous = e.selection;
            e.set_selection(Selection::caret(previous.ordered_range().end));
            let ok = e.insert_text_plain(&text, "引用资料");
            if !ok {
                e.set_selection(previous)
            }
            cx.notify();
            ok
        });
        if !ok {
            self.capture.status = "无法写入当前笔记，选段仍保留".into();
            cx.notify();
            return;
        }
        self.observe_edits(target.editor.clone(), cx);
        self.capture.target = attachments::Target::new(self, target.editor, cx);
        self.capture.status = "引文正在保存…".into();
        self.after_save(w, cx, move |s, _, cx| {
            s.capture.status = match db.confirm_citation(&anchor.id) {
                Ok(()) => {
                    s.capture.citations.push(anchor);
                    "引文已存入笔记 · 按住 Ctrl 或 ⌘ 点击「回到原句」可定位".into()
                }
                Err(e) => format!("笔记已存，引用索引未确认 · {e}"),
            };
            cx.notify()
        });
        cx.notify()
    }
    pub(super) fn choose_note(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.capture_progress();
        self.capture.page = Page::Notes;
        self.capture.note_rows = match self.repo.list_all_sheet_summaries() {
            Ok(v) => v,
            Err(e) => {
                self.capture.status = e.to_string();
                vec![]
            }
        };
        let input = self.capture.note_filter.as_ref().unwrap();
        input.update(cx, |i, cx| i.set_value("", w, cx));
        w.focus(&input.read(cx).focus_handle(cx), cx);
        cx.notify()
    }
    fn cite_into(&mut self, id: Option<NoteId>, w: &mut Window, cx: &mut Context<Self>) {
        self.after_save(w, cx, move |s, w, cx| {
            let before = s.active_sheet_id.clone();
            if let Some(id) = &id {
                s.open_sheet(id.clone(), cx)
            } else {
                s.create_sheet_in_group(Some(FolderId("inbox".into())), w, cx)
            }
            if s.active_sheet_id.is_none()
                || match id {
                    Some(id) => s.active_sheet_id.as_ref() != Some(&id),
                    None => s.active_sheet_id == before,
                }
            {
                s.capture.status = "无法打开目标笔记，未插入引文".into();
                cx.notify();
                return;
            }
            s.active_editor_pane = EditorPaneSide::Primary;
            s.editor_session.update(cx, |e, cx| {
                e.set_selection(Selection::caret(ByteOffset(e.snapshot.len_bytes())));
                cx.notify()
            });
            s.capture.target = attachments::Target::new(s, s.editor_session.clone(), cx);
            s.capture.page = Page::Read;
            w.focus(&s.shell_focus, cx);
            s.cite_here(w, cx)
        })
    }
    pub(super) fn capture_notes(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = &self.capture;
        let input = p.note_filter.as_ref().unwrap();
        let q = input.read(cx).value().trim().to_lowercase();
        let mut list = div()
            .id("capture-note-picker")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(7.))
            .p(px(20.))
            .child("将选段和来源追加到笔记末尾 · 笔记可能参与同步")
            .child(self.capture_field(input))
            .child(self.cap_btn(
                "new-note",
                "＋ 在收件箱新建笔记并引用",
                true,
                cx,
                |s, w, cx| s.cite_into(None, w, cx),
            ));
        for (i, row) in p
            .note_rows
            .iter()
            .filter(|r| {
                r.title.to_lowercase().contains(&q) || r.preview.to_lowercase().contains(&q)
            })
            .take(100)
            .enumerate()
        {
            let id = row.id.clone();
            list = list.child(
                self.cap_btn(
                    format!("note-{i}"),
                    format!("{}    {}", short(&row.title, 40), short(&row.preview, 52)),
                    false,
                    cx,
                    move |s, w, cx| s.cite_into(Some(id.clone()), w, cx),
                )
                .truncate(),
            )
        }
        list.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_caption_cites_its_owner_without_inferred_title_or_unselected_text() {
        // Title normalization trims the first 96 characters a second time.
        let title = "甲".repeat(95);
        let caption = "配图说明";
        let article = Article {
            summary: Summary {
                title: title.clone(),
                author: "甲".into(),
                platform: "x".into(),
                ..Default::default()
            },
            blocks: vec![
                Block {
                    kind: "post".into(),
                    relation: "original".into(),
                    author: "甲".into(),
                    text: format!("{title} 未选择的原帖"),
                    ..Default::default()
                },
                Block {
                    kind: "post".into(),
                    relation: "quote".into(),
                    author: "丙".into(),
                    post_id: "c".into(),
                    url: "https://example.org/c".into(),
                    text: "未选择的引文".into(),
                    ..Default::default()
                },
                Block {
                    kind: "image".into(),
                    post_id: "c".into(),
                    text: format!("{caption}未选的后半句"),
                    ..Default::default()
                },
            ],
            notes: vec!["私人备注".into()],
            ..Default::default()
        };
        let output = citation_text(
            &article,
            &Anchor {
                id: "sample".into(),
                ranges: vec![Span {
                    block: 2,
                    start: 0,
                    end: caption.len(),
                }],
                ..Default::default()
            },
        );
        for field in ["丙", "https://example.org/c", caption, "原帖作者 甲"] {
            assert!(output.contains(field), "{output}");
        }
        for field in [&*title, "未选", "私人备注"] {
            assert!(!output.contains(field), "{output}");
        }
    }

    #[test]
    fn repost_without_original_separates_the_speaker_from_the_original_byline() {
        let article = Article {
            summary: Summary {
                title: "转发的观点".into(),
                author: "甲".into(),
                published: "四月".into(),
                platform: "weibo".into(),
                ..Default::default()
            },
            blocks: vec![Block {
                kind: "post".into(),
                relation: "repost".into(),
                author: "乙".into(),
                text: "转发的观点".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let output = citation_text(
            &article,
            &Anchor {
                ranges: vec![Span {
                    block: 0,
                    start: 0,
                    end: "转发".len(),
                }],
                ..Default::default()
            },
        );
        assert!(output.contains("乙 · 转发语"));
        assert!(output.contains("原帖作者 甲 · 原帖发布于 四月"));
        assert!(!output.contains("的观点"));
    }
}
