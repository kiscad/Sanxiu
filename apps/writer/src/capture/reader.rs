use super::*;
use std::cell::Cell;
use unicode_segmentation::UnicodeSegmentation;

// Logical offsets survive changes to the font, window and column width. Each
// page has its own tracker, so a delayed layout cannot scroll a new article.
#[derive(Default)]
pub(super) struct Lines {
    visible: Cell<Option<(usize, usize)>>,
    target: Cell<Option<(usize, usize, bool)>>,
}
impl Lines {
    pub(super) fn seek(&self, block: usize, byte: usize, only_if_hidden: bool) {
        self.target
            .set((byte > 0).then_some((block, byte, only_if_hidden)));
    }
    pub(super) fn offset(&self, block: usize) -> usize {
        self.visible
            .get()
            .filter(|&(i, _)| i == block)
            .map_or(0, |(_, offset)| offset)
    }

    fn laid_out(
        &self,
        block: usize,
        text: &gpui_kit::TextLayout,
        scroll: &ScrollHandle,
        w: &mut Window,
    ) {
        let page = scroll.bounds();
        let bounds = text.bounds();
        let top = page.top();
        if scroll.top_item() == block + 1 {
            // Read just inside the left edge of the first visible line.
            let y = top + text.line_height() * 0.5;
            let index = if y > bounds.top() && y < bounds.bottom() {
                text.index_for_position(gpui_kit::point(bounds.left() + px(1.), y))
                    .unwrap_or_else(|i| i)
            } else {
                0
            };
            self.visible.set(Some((block, index)));
        }
        let Some((i, at, only_if_hidden)) = self.target.get() else {
            return;
        };
        if i != block {
            return;
        }
        self.target.set(None);
        let Some(mut pos) = text.position_for_index(at) else {
            return;
        };
        // GPUI maps a soft-wrap boundary to the previous line's trailing
        // edge. If the next line begins with that byte, use its leading edge.
        // Otherwise reopening repeatedly would move up a line each time.
        let next = pos.y + text.line_height() * 1.5;
        if next < bounds.bottom()
            && pos.x > bounds.left()
            && text
                .index_for_position(gpui_kit::point(bounds.left() + px(1.), next))
                .unwrap_or_else(|i| i)
                == at
        {
            pos.y += text.line_height();
        }
        if only_if_hidden && pos.y >= top && pos.y + text.line_height() <= page.bottom() {
            return;
        }
        let scroll = scroll.clone();
        let before = scroll.offset();
        let to = (before.y + top + px(5.) - pos.y).clamp(-scroll.max_offset().y, px(0.));
        if (to - before.y).abs() > px(1.) {
            w.on_next_frame(move |w, _| {
                if scroll.offset() == before {
                    scroll.set_offset(gpui_kit::point(before.x, to));
                    w.refresh();
                }
            });
        }
    }
}

pub(super) fn relation(kind: &str) -> &'static str {
    match kind {
        "original" => "原帖",
        "continuation" => "续帖",
        "quote" => "引用",
        "reply" => "回复",
        "repost" => "转发语",
        "comment" => "评论",
        _ => "关系未核对",
    }
}
pub(super) fn boundary(text: &str, pos: usize) -> usize {
    if pos >= text.len() {
        return text.len();
    }
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .take_while(|&i| i <= pos)
        .last()
        .unwrap_or(0)
}
pub(super) fn ranges(blocks: &[Block], mut a: (usize, usize), mut b: (usize, usize)) -> Vec<Span> {
    if b < a {
        std::mem::swap(&mut a, &mut b)
    }
    if b.0 >= blocks.len() {
        return vec![];
    }
    (a.0..=b.0)
        .filter_map(|i| {
            let block = &blocks[i];
            let start = if i == a.0 {
                boundary(&block.text, a.1)
            } else {
                0
            };
            let end = if i == b.0 {
                boundary(&block.text, b.1)
            } else {
                block.text.len()
            };
            (block.kind != "gap" && end > start).then_some(Span {
                block: i,
                start,
                end,
            })
        })
        .collect()
}
/// Human-readable numbers reflect the saved order, never a guess about
/// sequence from a screen name. Only explicit post IDs can own media.
pub(super) struct Posts<'a> {
    owners: HashMap<&'a str, (usize, usize)>,
    positions: HashMap<usize, usize>,
}
impl<'a> Posts<'a> {
    pub(super) fn new(a: &'a Article) -> Self {
        let mut owners = HashMap::new();
        let mut positions = HashMap::new();
        for (i, b) in a
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.kind == "post")
        {
            let n = positions.len() + 1;
            positions.insert(i, n);
            if !b.post_id.is_empty() {
                owners.insert(b.post_id.as_str(), (i, n));
            }
        }
        Self { owners, positions }
    }
    pub(super) fn get(&self, id: &str) -> Option<(usize, usize)> {
        self.owners.get(id).copied()
    }
    pub(super) fn number(&self, i: usize) -> Option<usize> {
        self.positions.get(&i).copied()
    }

    pub(super) fn visible(&self, article: &Article, i: usize, author_only: bool) -> bool {
        if !author_only {
            return true;
        }
        let b = &article.blocks[i];
        if b.kind == "gap" {
            return true;
        }
        let ix = if b.kind == "post" {
            i
        } else if let Some((index, _)) = self.get(&b.post_id) {
            index
        } else {
            return b.kind != "image"
                && b.post_id.is_empty()
                && (b.author.is_empty() || b.author == article.summary.author);
        };
        let owner = &article.blocks[ix];
        owner.author == article.summary.author
            && (matches!(owner.relation.as_str(), "original" | "continuation")
                || (owner.relation.is_empty()
                    && ix > 0
                    && article.blocks[ix - 1].kind == "gap"
                    && article.blocks[ix - 1].post_id == owner.parent_id))
    }
}
impl Panel {
    fn nearby(&self, i: usize) -> bool {
        i + 4 >= self.scroll.top_item() && i <= self.scroll.bottom_item().saturating_add(5)
    }
    fn drag_ranges(&self, start: (usize, usize), end: (usize, usize)) -> Vec<Span> {
        let article = self.article();
        let mut selection = ranges(&article.blocks, start, end);
        if self.filter_author {
            let posts = Posts::new(&article);
            selection.retain(|r| posts.visible(&article, r.block, true));
        }
        selection
    }
    pub(super) fn maintain_position(&self) {
        let item = self.scroll.top_item();
        if item > 0 {
            self.lines
                .seek(item - 1, self.lines.offset(item - 1), false);
            self.scroll.scroll_to_top_of_item(item)
        }
    }
}
// Search and selection must compare the same whole graphemes, including
// emoji modifiers. Both cursors advance only once through the block.
fn find_spans(text: &str, query: &str, block: usize, out: &mut Vec<Span>) {
    let mut boundaries = text.grapheme_indices(true).map(|(i, _)| i).peekable();
    let mut left = 0;
    for (start, _) in text.match_indices(query) {
        while let Some(i) = boundaries.next_if(|&i| i <= start) {
            left = i;
        }
        let begin = left;
        while let Some(i) = boundaries.next_if(|&i| i < start + query.len()) {
            left = i;
        }
        let span = Span {
            block,
            start: begin,
            end: boundaries.peek().copied().unwrap_or(text.len()),
        };
        if out.last() != Some(&span) {
            out.push(span);
        }
    }
}
impl WriterWorkspace {
    pub(super) fn capture_find(&mut self, previous: bool, cx: &mut Context<Self>) {
        let p = &mut self.capture;
        let Some(a) = &p.current else { return };
        let q = p.find.as_ref().unwrap().read(cx).value();
        let q = q.trim();
        if q.is_empty() {
            return;
        }
        let mut matches = vec![];
        let posts = Posts::new(a);
        for (i, b) in a.blocks.iter().enumerate() {
            if b.kind != "gap" && posts.visible(a, i, p.filter_author) {
                find_spans(&b.text, q, i, &mut matches);
            }
        }
        if matches.is_empty() {
            p.status = "没有找到这句话".into()
        } else {
            let n = matches.len();
            let cur = p
                .selection
                .first()
                .and_then(|r| matches.iter().position(|s| s == r));
            let index = if previous {
                (cur.unwrap_or(0) + n - 1) % n
            } else {
                cur.map_or(0, |i| (i + 1) % n)
            };
            p.select(vec![matches[index].clone()]);
            p.status = format!("文中匹配   {} / {n}", index + 1);
        }
        cx.notify()
    }
    fn capture_text(&self, a: &Article, i: usize, cx: &mut Context<Self>) -> Row {
        let b = &a.blocks[i];
        let p = &self.capture;
        let t = self.theme();
        let mut runs = vec![];
        let active = p.selection.iter().find(|r| r.block == i);
        if let Some(r) = active {
            runs.push((
                r.start..r.end,
                gpui_kit::HighlightStyle {
                    background_color: Some(t.editor_selection_focused),
                    ..Default::default()
                },
            ));
        } else {
            let mut spans = p
                .marks
                .iter()
                .filter(|m| m.revision_id == a.summary.revision_id)
                .flat_map(|m| &m.ranges)
                .filter(|s| s.block == i)
                .map(|r| r.start..r.end)
                .collect::<Vec<_>>();
            spans.sort_by_key(|s| s.start);
            let mut end = 0;
            for mut range in spans {
                range.start = range.start.max(end);
                if range.start < range.end {
                    end = range.end;
                    runs.push((
                        range,
                        gpui_kit::HighlightStyle {
                            background_color: Some(t.warning.opacity(0.28)),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
        let text = gpui_kit::StyledText::new(b.text.clone()).with_highlights(runs);
        let layout = text.layout().clone();
        let drag = layout.clone();
        let progress = layout.clone();
        let lines = p.lines.clone();
        let scroll = p.scroll.clone();
        div()
            .on_children_prepainted(move |_, w, _| lines.laid_out(i, &progress, &scroll, w))
            .id(("cap-text", i))
            .debug_selector(move || format!("cap-text-{i}"))
            .cursor_text()
            .child(text)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, e: &gpui_kit::MouseDownEvent, w, cx| {
                    let p = &mut s.capture;
                    let a = p.article();
                    let pos = layout.index_for_position(e.position).unwrap_or_else(|i| i);
                    if e.click_count >= 2 {
                        p.selection = ranges(&a.blocks, (i, 0), (i, a.blocks[i].text.len()));
                        p.mouse = None;
                    } else if e.modifiers.shift && !p.selection.is_empty() {
                        let r = &p.selection[0];
                        p.selection = p.drag_ranges((r.block, r.start), (i, pos));
                    } else {
                        p.selection.clear();
                        p.mouse = Some((i, pos))
                    }
                    p.status.clear();
                    w.focus(&s.shell_focus, cx);
                    cx.notify()
                }),
            )
            .on_mouse_move(cx.listener(move |s, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button == Some(MouseButton::Left)
                    && let Some(origin) = s.capture.mouse
                {
                    let pos = drag.index_for_position(e.position).unwrap_or_else(|i| i);
                    let selection = s.capture.drag_ranges(origin, (i, pos));
                    if s.capture.selection != selection {
                        s.capture.selection = selection;
                        cx.notify()
                    }
                }
            }))
    }
    fn reading_block(
        &self,
        a: &Article,
        posts: &Posts<'_>,
        i: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.theme();
        let p = &self.capture;
        let b = &a.blocks[i];
        let fs = p.size;
        let mut el = div()
            .flex_shrink_0()
            .w_full()
            .py(px(8.))
            .text_size(px(fs))
            .line_height(px(fs * 1.77));
        if !posts.visible(a, i, p.filter_author) {
            return div().h(px(1.)).flex_shrink_0();
        }
        match b.kind.as_str() {
            "gap" => {
                return el
                    .p(px(10.))
                    .bg(t.bg_dashboard)
                    .text_sm()
                    .text_color(t.warning)
                    .child(format!("未收录   ·   {}", b.text));
            }
            "post" => {
                let by = if b.author.is_empty() {
                    "作者未记录"
                } else {
                    &b.author
                };
                let n = posts.number(i).unwrap();
                let mut header = div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.))
                    .text_sm()
                    .text_color(t.accent)
                    .child(format!(
                        "第 {n} 帖   ·   {}    {}    {}",
                        relation(&b.relation),
                        by,
                        b.published
                    ));
                if let Some((parent, number)) = posts.get(&b.parent_id) {
                    header = header.child(self.cap_btn(
                        format!("parent-{i}"),
                        format!("↩ 第 {number} 帖"),
                        false,
                        cx,
                        move |s, _, cx| {
                            let p = &mut s.capture;
                            p.jump_from = Some(p.scroll.top_item());
                            p.filter_author = false;
                            p.selection.clear();
                            p.scroll.scroll_to_top_of_item(parent + 1);
                            cx.notify()
                        },
                    ))
                } else if !b.parent_id.is_empty() {
                    header = header.child(div().text_color(t.warning).child("上文未收录"))
                }
                el = el
                    .border_t_1()
                    .border_color(t.hairline)
                    .pt(px(12.))
                    .child(header);
                if matches!(b.relation.as_str(), "reply" | "quote" | "comment") {
                    el = el
                        .pl(px(18.))
                        .border_l_2()
                        .border_color(t.hairline)
                        .bg(t.bg_dashboard)
                }
            }
            "heading" => {
                el = el
                    .pt(px(20.))
                    .text_color(t.fg_heading)
                    .text_size(px(fs + if b.level <= 2 { 6. } else { 2. }))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            }
            "quote" => {
                el = el
                    .pl(px(15.))
                    .border_l_2()
                    .border_color(t.accent)
                    .text_color(t.fg_secondary)
            }
            "code" | "table" => {
                let copy = b.text.clone();
                return el
                    .bg(t.bg_code)
                    .rounded(px(7.))
                    .p(px(14.))
                    .text_size(px(fs - 1.))
                    .line_height(px(fs * 1.55))
                    .child(self.cap_btn(
                        format!("copy-code-{i}"),
                        if b.kind == "code" {
                            "复制代码"
                        } else {
                            "复制表格"
                        },
                        false,
                        cx,
                        move |s, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            s.capture.status = "已复制 · 保留原始缩进".into();
                            cx.notify()
                        },
                    ))
                    .child(
                        div()
                            .id(("pre", i))
                            .overflow_x_scroll()
                            .whitespace_nowrap()
                            .font_family("monospace")
                            .child(self.capture_text(a, i, cx)),
                    );
            }
            "image" => {
                if !b.author.is_empty() || !b.post_id.is_empty() {
                    el = el.child(div().text_sm().text_color(t.fg_secondary).child(
                        if let Some((_, n)) = posts.get(&b.post_id) {
                            format!("第 {n} 帖配图    {}", b.author)
                        } else {
                            format!("配图    {}", b.author)
                        },
                    ))
                }
                el = el.text_sm().text_color(t.fg_secondary);
                let nearby = p.nearby(i);
                if !nearby && p.images.contains_key(&b.image) {
                    el = el.child(div().h(px(300.)).bg(t.bg_dashboard))
                } else if let Some(path) = p.images.get(&b.image) {
                    let path = path.clone();
                    el = el.child(
                        div()
                            .id(("zoom", i))
                            .cursor_pointer()
                            .child(
                                gpui_kit::img(path.clone())
                                    .image_cache(p.image_cache.as_ref().unwrap())
                                    .w_full()
                                    .h(px(300.))
                                    .object_fit(gpui_kit::ObjectFit::Contain),
                            )
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.capture.fullscreen_image = Some(path.clone());
                                cx.notify()
                            })),
                    )
                } else {
                    el = el.child(
                        div()
                            .p(px(12.))
                            .bg(t.bg_dashboard)
                            .text_color(t.warning)
                            .child("图片未保存或无法校验   ")
                            .when(
                                b.image.is_empty()
                                    && !a.summary.trashed
                                    && !a.summary.request_id.is_empty(),
                                |d| {
                                    d.child(self.cap_btn(
                                        format!("fill-{i}"),
                                        "从本机补图",
                                        false,
                                        cx,
                                        move |s, w, cx| s.replace_image(i, w, cx),
                                    ))
                                },
                            ),
                    )
                }
            }
            "list" => el = el.pl(px(16.)).border_l_2().border_color(t.hairline),
            "footnote" => el = el.text_color(t.fg_secondary).text_sm(),
            "formula" => el = el.p(px(12.)).bg(t.bg_code),
            _ => {}
        }
        if !b.text.is_empty() {
            el = el.child(self.capture_text(a, i, cx))
        }
        if b.url.starts_with("https://") || b.url.starts_with("http://") {
            let url = b.url.clone();
            el = el.child(
                self.cap_btn(
                    format!("url-{i}"),
                    format!("↗ {}", short(&url, 55)),
                    false,
                    cx,
                    move |_, _, cx| cx.open_url(&url),
                )
                .max_w_full()
                .truncate(),
            )
        }
        el
    }
    pub(super) fn render_reader(&self, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme();
        let p = &self.capture;
        let Some(a) = &p.current else {
            return div().p(px(36.)).child("打开本机资料…").into_any_element();
        };
        // Programmatic jumps are applied during layout without a wheel event.
        // Re-evaluate image placeholders once the *new* viewport is known.
        if !p.images.is_empty() {
            let scroll = p.scroll.clone();
            let before = (scroll.top_item(), scroll.bottom_item());
            let workspace = cx.weak_entity();
            w.on_next_frame(move |_, cx| {
                if before != (scroll.top_item(), scroll.bottom_item()) {
                    let _ = workspace.update(cx, |_, cx| cx.notify());
                }
            });
        }
        let s = &a.summary;
        let edition = if p.versions.len() > 1 {
            p.versions
                .iter()
                .position(|v| v.revision_id == s.revision_id)
                .map(|i| {
                    format!(
                        "     ·     第 {} / {} 版",
                        p.versions.len() - i,
                        p.versions.len()
                    )
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        let mut head = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .flex_shrink_0()
            .pt(px(26.))
            .pb(px(16.))
            .child(div().text_color(t.accent).text_sm().child(format!(
                "{}     ·     {}     ·     收藏于 {}{edition}",
                platform(&s.platform),
                scope(s),
                history::timestamp(s.saved_at)
            )))
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_size(px(p.size + 10.))
                    .line_height(px(p.size * 2.2))
                    .text_color(t.fg_heading)
                    .child(s.title.clone()),
            );
        if !s.author.is_empty() || !s.published.is_empty() {
            let (author, date) = attribution(a);
            head = head.child(
                div()
                    .text_sm()
                    .text_color(t.fg_secondary)
                    .child(format!("{author}     {date}")),
            )
        }
        if !s.url.is_empty() {
            let url = s.url.clone();
            head = head.child(
                self.cap_btn(
                    "url",
                    format!("打开原站 ↗    {}", short(&url, 76)),
                    false,
                    cx,
                    move |_, _, cx| {
                        if url.starts_with("https://") || url.starts_with("http://") {
                            cx.open_url(&url)
                        }
                    },
                )
                .truncate(),
            )
        }
        if s.scope == "link" {
            head = head.child("只保存了网址，离线时没有正文。可以补录获准留存的内容。")
        }
        if !s.trashed && (s.scope != "full" || matches!(s.platform.as_str(), "x" | "weibo")) {
            head = head.child(div().flex().child(self.cap_btn(
                "supplement",
                "＋ 补录正文与配图",
                s.scope == "link",
                cx,
                Self::start_discussion,
            )))
        }
        if !s.author.is_empty()
            && a.blocks
                .iter()
                .any(|b| b.kind == "post" && b.author == s.author && b.relation == "original")
        {
            head = head.child(self.cap_btn(
                "author",
                if p.filter_author {
                    "展开已存上下文"
                } else {
                    "只看原作者主线"
                },
                p.filter_author,
                cx,
                |s, _, cx| {
                    s.capture.filter_author = !s.capture.filter_author;
                    s.capture.mouse = None;
                    s.capture.selection.clear();
                    cx.notify()
                },
            ))
        }
        for gap in &a.gaps {
            head = head.child(
                div()
                    .text_sm()
                    .text_color(t.warning)
                    .child(format!("未收录   ·   {gap}")),
            )
        }
        for note in &a.notes {
            head = head.child(
                div()
                    .p(px(10.))
                    .bg(t.bg_dashboard)
                    .text_sm()
                    .child(format!("我的说明    {note}")),
            )
        }
        let mut page = div()
            .id("reading-page")
            .size_full()
            .max_w(px(if p.large { 1000. } else { 740. }))
            .px(px(24.))
            .overflow_y_scroll()
            .track_scroll(&p.scroll)
            .on_scroll(cx.listener(|s, _, _, cx| {
                s.capture.keep_unread = false;
                cx.notify()
            }))
            .child(head)
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, _, _| s.capture.mouse = None),
            );
        let posts = Posts::new(a);
        // Bound the decoded-image cache to this viewport. Multiple blocks may
        // use the same file. Keep it while any of its appearances is nearby.
        if let Some(cache) = &p.image_cache {
            let keep: HashSet<_> = a
                .blocks
                .iter()
                .enumerate()
                .filter(|(i, b)| {
                    !b.image.is_empty() && p.nearby(*i) && posts.visible(a, *i, p.filter_author)
                })
                .map(|(_, b)| &b.image)
                .collect();
            cache.update(cx, |cache, cx| {
                for (key, path) in &p.images {
                    if !keep.contains(key) {
                        cache.remove(&path.clone().into(), w, cx);
                    }
                }
            });
        }
        for i in 0..a.blocks.len() {
            page = page.child(self.reading_block(a, &posts, i, cx))
        }
        page = page.child(
            div()
                .h(px(110.))
                .pt(px(26.))
                .text_color(t.fg_muted)
                .text_sm()
                .child("已到本次保存内容的末尾"),
        );
        let mut row = div().flex().flex_1().min_h_0().child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .justify_center()
                .child(page),
        );
        if p.split && !p.immersive && w.viewport_size().width >= px(840.) {
            let view = if self.active_editor_pane == EditorPaneSide::Secondary {
                self.secondary_view.as_ref().unwrap_or(&self.editor_view)
            } else {
                &self.editor_view
            };
            row = row.child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .border_l_1()
                    .border_color(t.hairline)
                    .child(view.clone()),
            )
        }
        let mut surface = div().flex_1().min_h_0().flex().flex_col().child(row);
        if !p.immersive || !p.selection.is_empty() {
            let mut tools = div()
                .border_t_1()
                .border_color(t.hairline)
                .p(px(9.))
                .bg(t.bg_toolbar)
                .flex()
                .items_center()
                .gap(px(6.))
                .flex_wrap()
                .text_xs()
                .text_color(t.fg_secondary);
            if p.split && self.secondary_view.is_some() && w.viewport_size().width >= px(840.) {
                let (label, side) = match self.active_editor_pane {
                    EditorPaneSide::Primary => ("切换到右侧笔记", EditorPaneSide::Secondary),
                    EditorPaneSide::Secondary => ("切换到左侧笔记", EditorPaneSide::Primary),
                };
                tools =
                    tools.child(
                        self.cap_btn("other-pane", label, false, cx, move |s, w, cx| {
                            s.after_save(w, cx, move |s, _, cx| {
                                s.active_editor_pane = side;
                                s.capture.target =
                                    attachments::Target::new(s, s.target_editor_session(side), cx);
                                cx.notify()
                            })
                        }),
                    );
            }
            if p.selection.is_empty() {
                if let Some(restore) = p.jump_from {
                    tools = tools.child(self.cap_btn(
                        "jump-back",
                        "回到跳转前",
                        false,
                        cx,
                        move |s, _, cx| {
                            s.capture.scroll.scroll_to_top_of_item(restore);
                            s.capture.jump_from = None;
                            cx.notify()
                        },
                    ))
                }
                tools = tools
                    .child(
                        div()
                            .w(px(212.))
                            .child(self.capture_field(p.find.as_ref().unwrap())),
                    )
                    .child(self.cap_btn("find-prev", "上一处", false, cx, |s, w, cx| {
                        w.focus(&s.shell_focus, cx);
                        s.capture_find(true, cx)
                    }))
                    .child(self.cap_btn("find-next", "下一处", false, cx, |s, w, cx| {
                        w.focus(&s.shell_focus, cx);
                        s.capture_find(false, cx)
                    }))
                    .child(div().flex_1())
                    .child("拖选原句或双击整段可划线、引用");
            } else {
                let editor = self.target_editor_session(self.active_editor_pane);
                let title = short(&editor.read(cx).snapshot.text_string(), 14);
                tools = tools
                    .child(self.cap_btn("clear", "取消选择", false, cx, |s, w, cx| {
                        s.capture.selection.clear();
                        w.focus(&s.shell_focus, cx);
                        cx.notify()
                    }))
                    .child(self.cap_btn("copy", "复制", false, cx, |s, _, cx| s.capture_copy(cx)))
                    .child(
                        div()
                            .min_w(px(150.))
                            .flex_1()
                            .child(self.capture_field(p.comment.as_ref().unwrap())),
                    )
                    .child(self.cap_btn("mark", "划线", false, cx, Self::capture_mark))
                    .child(self.cap_btn(
                        "cite",
                        format!(
                            "引用到「{}」",
                            if title.is_empty() {
                                "空白笔记"
                            } else {
                                &title
                            }
                        ),
                        true,
                        cx,
                        Self::cite_here,
                    ))
                    .child(self.cap_btn("choose-note", "其他笔记…", false, cx, Self::choose_note))
                    .child("引文随笔记同步");
            }
            surface = surface.child(tools)
        }
        surface.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn author_filter_excludes_hidden_replies_and_their_images_from_quotes() {
        let mut a = Article::default();
        a.summary.author = "A".into();
        for (who, kind, id, relationship) in [
            ("A", "post", "one", "original"),
            ("B", "post", "two", "reply"),
            ("", "image", "two", ""),
            ("A", "post", "three", "continuation"),
        ] {
            a.blocks.push(Block {
                kind: kind.into(),
                author: who.into(),
                post_id: id.into(),
                relation: relationship.into(),
                text: "abc".into(),
                ..Default::default()
            });
        }
        let mut p = Panel {
            current: Some(Arc::new(a)),
            filter_author: true,
            ..Default::default()
        };
        assert_eq!(
            p.drag_ranges((0, 1), (3, 2)),
            [
                Span {
                    block: 0,
                    start: 1,
                    end: 3
                },
                Span {
                    block: 3,
                    start: 0,
                    end: 2
                }
            ]
        );
        p.filter_author = false;
        assert_eq!(p.drag_ranges((0, 1), (3, 2)).len(), 4);
    }

    #[test]
    fn finding_the_next_match_compares_whole_graphemes() {
        for (text, query, expected) in [
            ("👍🏻 A 👍🏽", "👍", vec!["👍🏻", "👍🏽"]),
            ("👩‍👩‍👧‍👧👩", "👩", vec!["👩‍👩‍👧‍👧", "👩"]),
            ("éxé é", "́", vec!["é", "é"]),
        ] {
            let mut hits = vec![];
            find_spans(text, query, 0, &mut hits);
            assert_eq!(
                hits.iter()
                    .map(|r| &text[r.start..r.end])
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
}
