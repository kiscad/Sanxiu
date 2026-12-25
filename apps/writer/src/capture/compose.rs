//! Explicit, local additions to a source. Never expose browser or file-system
//! privileges to a pasted URL. Keep each picture attached to its own post.
use super::*;

type InputField = Entity<InputState>;

struct Picture {
    block: Block,
    path: Option<PathBuf>,
    caption: InputField,
}

struct Part {
    block: Block,
    images: Vec<Picture>,
}

struct Fields {
    author: InputField,
    url: InputField,
    published: InputField,
    text: Entity<TextareaState>,
}

fn field(
    value: &str,
    hint: &'static str,
    w: &mut Window,
    cx: &mut Context<WriterWorkspace>,
) -> InputField {
    let field = cx.new(|cx| InputState::new(w, cx).placeholder(hint));
    if !value.is_empty() {
        field.update(cx, |i, cx| i.set_value(value.to_string(), w, cx));
    }
    field
}

impl Fields {
    fn new(block: &Block, w: &mut Window, cx: &mut Context<WriterWorkspace>) -> Self {
        let text = cx.new(|cx| {
            TextareaState::new(w, cx).placeholder(if block.kind == "gap" {
                "说明缺少的内容，例如「中间一帖未保存」"
            } else {
                "粘贴自己有权留存的原文。转述或自己的看法请分开填写。"
            })
        });
        text.update(cx, |t, cx| t.set_value(block.text.clone(), w, cx));
        Self {
            text,
            author: field(&block.author, "本条作者", w, cx),
            url: field(&block.url, "本条原链（可选）", w, cx),
            published: field(&block.published, "发布时间（可选）", w, cx),
        }
    }
    fn write(&self, b: &mut Block, cx: &Context<WriterWorkspace>) {
        b.text = self.text.read(cx).value().to_string();
        if b.kind != "gap" {
            b.author = self.author.read(cx).value().trim().to_owned();
            b.published = self.published.read(cx).value().trim().to_owned();
            if b.kind == "post" {
                b.url = self.url.read(cx).value().trim().to_owned();
            }
        }
    }
}

pub(super) struct Draft {
    id: String,
    source: Option<String>,
    platform: String,
    url: InputField,
    title: InputField,
    note: InputField,
    gaps: Vec<String>,
    parts: Vec<Part>,
    index: usize,
    fields: Fields,
    author: String,
    published: String,
    scope: &'static str,
    page: ScrollHandle,
    show_index: bool,
    picking_parent: bool,
    picking_relation: bool,
    next_id: usize,
}

fn label(b: &Block) -> &'static str {
    match b.kind.as_str() {
        "post" => reader::relation(&b.relation),
        "gap" => "缺口",
        "heading" => "标题",
        "paragraph" => "正文",
        "quote" => "引文",
        "image" => "图片",
        "code" => "代码",
        "list" => "列表",
        "table" => "表格",
        "footnote" => "脚注",
        "formula" => "公式",
        "link" => "链接",
        _ => "内容",
    }
}

impl Draft {
    fn new(a: Option<&Article>, w: &mut Window, cx: &mut Context<WriterWorkspace>) -> Self {
        let s = a.map(|a| a.summary.clone()).unwrap_or_default();
        let mut parts: Vec<Part> = Vec::new();
        for block in a.into_iter().flat_map(|a| &a.blocks) {
            if block.kind == "image"
                && let Some(part) = parts.last_mut()
                && part.block.kind != "gap"
                && part.block.post_id == block.post_id
            {
                part.images.push(Picture {
                    block: block.clone(),
                    path: None,
                    caption: field(&block.text, "图注（可选）", w, cx),
                });
            } else {
                parts.push(Part {
                    block: block.clone(),
                    images: vec![],
                })
            }
        }
        if parts.is_empty() {
            let post = a.is_none() || matches!(s.platform.as_str(), "x" | "weibo");
            parts.push(Part {
                block: Block {
                    kind: if post { "post" } else { "paragraph" }.into(),
                    author: s.author.clone(),
                    published: s.published.clone(),
                    relation: if post { "original" } else { "" }.into(),
                    ..Default::default()
                },
                images: vec![],
            });
        }
        let mut next_id = 1;
        let mut used: HashSet<_> = parts
            .iter()
            .flat_map(|p| [p.block.post_id.clone(), p.block.parent_id.clone()])
            .collect();
        for p in &mut parts {
            if p.block.kind == "post" && p.block.post_id.is_empty() {
                loop {
                    let id = format!("m{next_id}");
                    next_id += 1;
                    if used.insert(id.clone()) {
                        p.block.post_id = id;
                        break;
                    }
                }
            }
        }
        let index = parts
            .iter()
            .position(|p| p.block.kind == "gap")
            .unwrap_or(0);
        Self {
            id: event_id(),
            source: a.map(|_| s.source_id.clone()),
            platform: if a.is_none() {
                "x".to_string()
            } else {
                s.platform
            },
            url: field(&s.url, "整条讨论的主链接（可选）", w, cx),
            title: field(
                if a.is_some_and(inferred_title) {
                    ""
                } else {
                    &s.title
                },
                "标题（留空取首句）",
                w,
                cx,
            ),
            note: field("", "我的说明（仅留在本机）", w, cx),
            gaps: a.map(|a| a.gaps.clone()).unwrap_or_default(),
            fields: Fields::new(&parts[index].block, w, cx),
            author: s.author,
            published: s.published,
            parts,
            index,
            scope: "partial",
            page: ScrollHandle::new(),
            show_index: false,
            picking_parent: false,
            picking_relation: false,
            next_id,
        }
    }

    fn new_id(&mut self) -> String {
        loop {
            let id = format!("m{}", self.next_id);
            self.next_id += 1;
            if !self
                .parts
                .iter()
                .any(|p| p.block.post_id == id || p.block.parent_id == id)
            {
                return id;
            }
        }
    }
    fn flush(&mut self, cx: &Context<WriterWorkspace>) {
        self.fields.write(&mut self.parts[self.index].block, cx)
    }
    fn edit(&mut self, index: usize, w: &mut Window, cx: &mut Context<WriterWorkspace>) {
        self.index = index;
        self.show_index = false;
        self.picking_parent = false;
        self.picking_relation = false;
        self.fields = Fields::new(&self.parts[index].block, w, cx);
        self.page.scroll_to_item(0);
        w.focus(&self.fields.text.read(cx).focus_handle(cx), cx);
        cx.notify();
    }
    fn paragraph_after(&self, index: usize) -> Block {
        let owner = self.parts[..index]
            .last()
            .map(|p| &p.block)
            .filter(|b| matches!(b.kind.as_str(), "post" | "paragraph") && !b.post_id.is_empty());
        Block {
            kind: "paragraph".into(),
            post_id: owner.map(|b| b.post_id.clone()).unwrap_or_default(),
            author: owner.map(|b| b.author.clone()).unwrap_or_default(),
            ..Default::default()
        }
    }
    fn add(
        &mut self,
        kind: &'static str,
        rel: &'static str,
        w: &mut Window,
        cx: &mut Context<WriterWorkspace>,
    ) {
        let id = if kind == "post" || kind == "gap" {
            self.new_id()
        } else {
            String::new()
        };
        let prev = &self.parts[self.index].block;
        let mut block = Block {
            kind: kind.into(),
            relation: rel.into(),
            post_id: id,
            ..Default::default()
        };
        if !rel.is_empty() && rel != "original" {
            block.parent_id = prev.post_id.clone();
        }
        if rel == "continuation" {
            block.author = prev.author.clone()
        }
        if kind == "paragraph" {
            block = self.paragraph_after(self.index + 1);
        }
        let index = self.index + 1;
        self.parts.insert(
            index,
            Part {
                block,
                images: vec![],
            },
        );
        self.edit(index, w, cx);
    }

    fn input(
        &self,
        cx: &Context<WriterWorkspace>,
    ) -> Result<(CaptureInput, HashMap<usize, PathBuf>), String> {
        let mut blocks = vec![];
        let mut paths = HashMap::new();
        let mut author = self.author.clone();
        let mut published = self.published.clone();
        let mut found_author = false;
        let mut seen_posts = HashMap::new();
        for (i, p) in self.parts.iter().enumerate() {
            let b = &p.block;
            if b.text.trim().is_empty()
                && p.images.is_empty()
                && b.kind != "image"
                && (b.kind == "post" || b.url.is_empty())
            {
                return Err(format!("请填写第 {} 条内容，或移除空白条目", i + 1));
            }
            if b.kind == "post" && b.relation == "continuation" {
                let parent = seen_posts.get(&b.parent_id);
                if b.author.is_empty() || parent.copied() != Some(&b.author) {
                    return Err(format!(
                        "第 {} 条续帖需放在同一作者的上文之后，请核对作者与关联，或改为回复",
                        i + 1
                    ));
                }
            }
            if !found_author && (b.relation == "original" || (i == 0 && b.kind == "paragraph")) {
                if b.kind == "post" || !b.author.is_empty() {
                    author = b.author.clone();
                }
                if b.kind == "post" || !b.published.is_empty() {
                    published = b.published.clone();
                }
                found_author = true;
            }
            if b.kind == "post" {
                seen_posts.insert(&b.post_id, &b.author);
            }
            let mut copy = b.clone();
            if copy.kind == "paragraph" && !copy.post_id.is_empty() {
                let Some(who) = seen_posts.get(&copy.post_id) else {
                    return Err(format!("请将第 {} 条段落放在所属帖之后", i + 1));
                };
                copy.author = (*who).clone();
            }
            blocks.push(copy);
            for img in &p.images {
                if let Some(path) = &img.path {
                    paths.insert(blocks.len(), path.clone());
                }
                let mut image = img.block.clone();
                image.text = img.caption.read(cx).value().to_string();
                if !b.post_id.is_empty() && (image.post_id == b.post_id || img.path.is_some()) {
                    image.post_id = b.post_id.clone();
                    image.author = seen_posts
                        .get(&b.post_id)
                        .map(|a| (*a).clone())
                        .unwrap_or_else(|| b.author.clone());
                }
                blocks.push(image);
            }
        }
        let mut url = self.url.read(cx).value().trim().to_owned();
        if url.is_empty() && self.source.is_none() {
            url = blocks
                .iter()
                .find(|b| b.kind == "post" && b.relation == "original")
                .map(|b| b.url.clone())
                .unwrap_or_default();
        }
        Ok((
            CaptureInput {
                request_id: self.id.clone(),
                url,
                scope: self.scope.into(),
                author,
                published,
                title: self.title.read(cx).value().to_string(),
                note: self.note.read(cx).value().to_string(),
                platform: self.platform.clone(),
                blocks,
                gaps: self.gaps.clone(),
                ..Default::default()
            },
            paths,
        ))
    }
}

impl WriterWorkspace {
    pub(super) fn start_discussion(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.capture.page == Page::Read {
            self.capture_progress();
        }
        if self
            .capture
            .current
            .as_ref()
            .is_some_and(|a| a.summary.trashed)
        {
            return;
        }
        let draft = Draft::new(self.capture.current.as_deref(), w, cx);
        w.focus(&draft.fields.text.read(cx).focus_handle(cx), cx);
        self.capture.draft = Some(draft);
        self.capture.page = Page::Compose;
        self.capture.confirm = None;
        self.capture.status.clear();
        cx.notify();
    }
    pub(super) fn leave_composer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.capture.draft else {
            return;
        };
        if d.picking_parent || d.show_index || d.picking_relation {
            d.show_index = false;
            d.picking_relation = false;
            d.picking_parent = false;
            self.capture.status.clear();
            self.capture.confirm = None;
        } else if self.capture.confirm != Some("discard-draft") {
            self.capture.confirm = Some("discard-draft");
            self.capture.status = "尚未保存 · 再按 Esc 或点「放弃修改」丢弃草稿".into();
        } else {
            self.capture.confirm = None;
            self.capture.draft = None;
            self.capture.status.clear();
            self.capture.page = if self.capture.current.is_some() {
                Page::Read
            } else {
                Page::Inbox
            };
            if self.capture.page == Page::Inbox {
                self.reload_captures(cx)
            }
        }
        w.focus(&self.shell_focus, cx);
        cx.notify()
    }
    pub(super) fn save_composer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.capture.writing {
            return;
        }
        let Some(d) = &mut self.capture.draft else {
            return;
        };
        self.capture.confirm = None;
        d.flush(cx);
        let source = d.source.clone();
        match d.input(cx) {
            Ok((input, paths)) => self.submit_capture(input, paths, source, w, cx),
            Err(msg) => {
                self.capture.status = msg;
                cx.notify()
            }
        }
    }
    fn add_post_images(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let generation = self.generation;
        let Some(d) = &self.capture.draft else { return };
        let id = d.id.clone();
        let fields = d.fields.text.clone();
        let task = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("给当前条目配图".into()),
        });
        cx.spawn_in(w, async move |this, cx| {
            let Ok(Ok(Some(paths))) = task.await else {
                return;
            };
            let _ = cx.update(|w, cx| {
                this.update(cx, |s, cx| {
                    if s.generation == generation
                        && s.capture.page == Page::Compose
                        && !s.capture.writing
                        && let Some(d) = &mut s.capture.draft
                        && d.id == id
                        && d.fields.text == fields
                    {
                        for path in paths {
                            d.parts[d.index].images.push(Picture {
                                block: Block {
                                    kind: "image".into(),
                                    ..Default::default()
                                },
                                caption: field("", "图注（可选）", w, cx),
                                path: Some(path),
                            })
                        }
                        cx.notify()
                    }
                })
            });
        })
        .detach();
    }

    fn draft_btn(
        &self,
        id: impl Into<String>,
        text: impl Into<String>,
        active: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Draft, &mut Window, &mut Context<Self>) + 'static,
    ) -> Row {
        self.cap_btn(id, text, active, cx, move |s, w, cx| {
            if let Some(d) = &mut s.capture.draft {
                s.capture.status.clear();
                s.capture.confirm = None;
                d.flush(cx);
                action(d, w, cx);
                cx.notify()
            }
        })
    }
    fn draft_index(&self, d: &Draft, cx: &mut Context<Self>) -> Div {
        let choose = d.picking_parent;
        let mut list = div().flex().flex_col().gap(px(8.)).child(self.draft_btn(
            "cancel-index",
            "‹  继续编辑",
            false,
            cx,
            |d, _, _| {
                d.picking_parent = false;
                d.show_index = false;
            },
        ));
        if choose {
            list = list.child("选择关联的上文").child(self.draft_btn(
                "no-parent",
                "不指定上文",
                false,
                cx,
                |d, _, _| {
                    d.parts[d.index].block.parent_id.clear();
                    d.picking_parent = false;
                },
            ));
        }
        for (i, p) in d.parts.iter().enumerate() {
            if choose && (d.index == i || p.block.post_id.is_empty() || p.block.kind != "post") {
                continue;
            }
            let b = &p.block;
            let line = format!(
                "{}   ·   {}    {}    {}{}",
                i + 1,
                label(b),
                short(&b.author, 18),
                short(&b.text, 36),
                if p.images.is_empty() {
                    String::new()
                } else {
                    format!("   ·   {} 图", p.images.len())
                }
            );
            list = list.child(
                self.draft_btn(
                    format!("draft-goto-{i}"),
                    line,
                    !choose && i == d.index,
                    cx,
                    move |d, w, cx| {
                        if choose {
                            d.parts[d.index].block.parent_id = d.parts[i].block.post_id.clone();
                            d.picking_parent = false;
                        } else {
                            d.edit(i, w, cx)
                        }
                    },
                )
                .truncate(),
            );
        }
        list
    }

    pub(super) fn render_composer(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme();
        let d = self.capture.draft.as_ref().unwrap();
        let row = || div().flex().items_center().gap(px(7.)).flex_wrap();
        let page = div()
            .id("compose-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&d.page)
            .flex()
            .flex_col()
            .items_center()
            .p(px(14.));
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .flex_shrink_0()
            .w_full()
            .max_w(px(740.))
            .text_sm();
        if d.picking_parent || d.show_index {
            return page
                .child(col.child(self.draft_index(d, cx)))
                .into_any_element();
        }
        if self.capture.confirm == Some("discard-draft") {
            col = col.child(
                row()
                    .child(self.draft_btn("keep-editing", "继续编辑", true, cx, |_, _, _| {}))
                    .child(self.cap_btn(
                        "discard-draft",
                        "放弃修改",
                        false,
                        cx,
                        Self::leave_composer,
                    )),
            )
        }
        let i = d.index;
        let item = &d.parts[i];
        let b = &item.block;
        let count = d.parts.len();
        let mut header = row();
        if d.source.is_some() {
            header = header.child(div().text_color(t.fg_muted).text_xs().truncate().child(
                format!(
                    "{}    {}",
                    platform(&d.platform),
                    short(&d.url.read(cx).value(), 68)
                ),
            ));
        } else {
            for (key, name) in [("x", "X / Twitter"), ("weibo", "微博"), ("web", "其他")] {
                header = header.child(self.draft_btn(
                    format!("site-{key}"),
                    name,
                    d.platform == key,
                    cx,
                    move |d, _, _| d.platform = key.into(),
                ));
            }
            header = header.child(
                div()
                    .min_w(px(220.))
                    .flex_1()
                    .child(self.capture_field(&d.url)),
            );
        }
        col = col.child(header).child(self.capture_field(&d.title));
        let mut nav = row().child(self.draft_btn(
            "draft-index",
            format!("目录   {} / {}", i + 1, count),
            false,
            cx,
            |d, _, _| {
                d.show_index = true;
                d.page.scroll_to_item(0)
            },
        ));
        if i > 0 {
            nav = nav.child(self.draft_btn(
                "prev-part",
                "‹ 上一条",
                false,
                cx,
                move |d, w, cx| d.edit(i - 1, w, cx),
            ))
        }
        if i + 1 < count {
            nav = nav.child(self.draft_btn(
                "next-part",
                "下一条 ›",
                false,
                cx,
                move |d, w, cx| d.edit(i + 1, w, cx),
            ))
        }
        nav = nav.child(div().flex_1());
        if i > 0 {
            nav = nav.child(
                self.draft_btn("earlier", "前移", false, cx, move |d, _, _| {
                    d.parts.swap(i - 1, i);
                    d.index -= 1
                }),
            )
        }
        if i + 1 < count {
            nav = nav.child(self.draft_btn("later", "后移", false, cx, move |d, _, _| {
                d.parts.swap(i, i + 1);
                d.index += 1
            }))
        }
        if count > 1 {
            nav = nav.child(self.cap_btn(
                "remove-part",
                if self.capture.confirm == Some("remove-part") {
                    "确认移除"
                } else {
                    "移除本条"
                },
                false,
                cx,
                move |s, w, cx| {
                    let p = &mut s.capture;
                    let d = p.draft.as_mut().unwrap();
                    let key = &d.parts[i].block.post_id;
                    if matches!(d.parts[i].block.kind.as_str(), "post" | "gap")
                        && !key.is_empty()
                        && d.parts.iter().enumerate().any(|(j, p)| {
                            i != j
                                && (p.block.parent_id == *key
                                    || (d.parts[i].block.kind == "post" && p.block.post_id == *key))
                        })
                    {
                        p.status = "这条内容仍有关联的回复、引用或段落，请先调整它们".into();
                    } else if p.confirm == Some("remove-part") {
                        d.parts.remove(i);
                        d.edit(i.min(d.parts.len() - 1), w, cx);
                        p.confirm = None;
                        p.status.clear()
                    } else {
                        p.confirm = Some("remove-part");
                        p.status = "本条文字和配图将一起移出草稿".into()
                    }
                    cx.notify();
                },
            ));
        }
        col = col.child(nav);
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .border_1()
            .border_color(t.hairline)
            .rounded(px(8.))
            .p(px(12.))
            .bg(t.bg_dashboard);
        let mut what = row().child(div().text_color(t.accent).child(format!(
            "第 {} 条    {}",
            i + 1,
            label(b)
        )));
        if b.kind == "post" {
            let parent = d
                .parts
                .iter()
                .position(|p| !b.parent_id.is_empty() && b.parent_id == p.block.post_id);
            let name = parent
                .map(|j| format!("关联第 {} 条   ›", j + 1))
                .unwrap_or_else(|| "指定上文   ›".into());
            if count > 1 {
                what = what.child(self.draft_btn("choose-parent", name, false, cx, |d, _, _| {
                    d.picking_parent = true;
                    d.page.scroll_to_item(0)
                }))
            }
            what = what.child(div().flex_1()).child(self.draft_btn(
                "change-kind",
                "更改关系 ›",
                d.picking_relation,
                cx,
                |d, _, _| d.picking_relation = !d.picking_relation,
            ));
            if d.picking_relation {
                let mut choices = row();
                for kind in [
                    "original",
                    "continuation",
                    "reply",
                    "quote",
                    "repost",
                    "comment",
                ] {
                    choices = choices.child(self.draft_btn(
                        format!("relation-{kind}"),
                        reader::relation(kind),
                        b.relation == kind,
                        cx,
                        move |d, _, _| {
                            d.picking_relation = false;
                            let b = &mut d.parts[d.index].block;
                            b.relation = kind.into();
                            if kind == "original" {
                                b.parent_id.clear();
                            }
                        },
                    ));
                }
                card = card.child(choices)
            }
        } else if b.kind == "gap" {
            for (id, name) in [
                ("continuation", "补成续帖"),
                ("original", "补成原帖"),
                ("paragraph", "补成段落"),
            ] {
                // A gap named as a missing parent has to become a post.
                // A plain paragraph cannot own the replies that refer to it.
                if id == "paragraph"
                    && !b.post_id.is_empty()
                    && d.parts.iter().any(|p| p.block.parent_id == b.post_id)
                {
                    continue;
                }
                what = what.child(self.draft_btn(
                    format!("fill-{id}"),
                    name,
                    false,
                    cx,
                    move |d, w, cx| {
                        let new_id = d.new_id();
                        let gap = &d.parts[i].block;
                        let by = d.parts[i + 1..]
                            .iter()
                            .map(|p| &p.block)
                            .find(|b| {
                                b.kind == "post"
                                    && !gap.post_id.is_empty()
                                    && b.parent_id == gap.post_id
                                    && !b.author.is_empty()
                            })
                            .map_or(&d.author, |b| &b.author);
                        let previous = d.parts[..i]
                            .iter()
                            .rev()
                            .find(|p| {
                                p.block.kind == "post"
                                    && p.block.author == *by
                                    && matches!(
                                        p.block.relation.as_str(),
                                        "original" | "continuation"
                                    )
                            })
                            .map(|p| p.block.clone());
                        d.gaps.retain(|g| g != &gap.text);
                        if id == "paragraph" {
                            d.parts[i].block = d.paragraph_after(i);
                        } else {
                            let b = &mut d.parts[i].block;
                            b.text.clear();
                            b.kind = "post".into();
                            b.relation = id.into();
                            if b.post_id.is_empty() {
                                b.post_id = new_id;
                            }
                            if id == "continuation"
                                && let Some(prev) = previous
                            {
                                b.parent_id = prev.post_id;
                                b.author = prev.author;
                            }
                        }
                        d.edit(i, w, cx);
                    },
                ));
            }
        }
        card = card.child(what);
        if b.kind == "post" || (i == 0 && b.kind == "paragraph") {
            card = card.child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(150.))
                            .child(self.capture_field(&d.fields.author)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.))
                            .child(self.capture_field(&d.fields.published)),
                    ),
            );
            if b.kind == "post" {
                card = card.child(self.capture_field(&d.fields.url))
            }
        }
        card = card.child(
            Textarea::new(&d.fields.text)
                .h(px(128.))
                .bg(t.bg_editor)
                .text_color(t.fg_primary)
                .border_color(t.hairline),
        );
        for (j, pic) in item.images.iter().enumerate() {
            let name = if let Some(path) = &pic.path {
                short(&path.file_name().unwrap_or_default().to_string_lossy(), 22)
            } else if pic.block.image.is_empty() {
                "缺图".into()
            } else {
                format!("已存配图 {}", j + 1)
            };
            card = card.child(
                row()
                    .child(div().text_xs().child(name))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(150.))
                            .child(self.capture_field(&pic.caption)),
                    )
                    .child(self.draft_btn(
                        format!("remove-pic-{j}"),
                        "移除",
                        false,
                        cx,
                        move |d, _, _| {
                            d.parts[i].images.remove(j);
                        },
                    )),
            );
        }
        let mut add = row();
        if b.kind != "gap" {
            add = add.child(self.cap_btn("post-images", "配图", false, cx, Self::add_post_images));
        }
        add = add.child(div().flex_1()).child(
            div()
                .text_xs()
                .text_color(t.fg_muted)
                .child("在本条之后添加"),
        );
        for (kind, rel, name) in [
            ("post", "continuation", "续帖"),
            ("post", "reply", "回复"),
            ("post", "quote", "引用"),
            ("post", "repost", "转发"),
            ("post", "original", "原帖"),
            ("paragraph", "", "段落"),
            ("gap", "", "缺口"),
        ] {
            if b.kind != "post" && !rel.is_empty() && rel != "original" {
                continue;
            }
            add = add.child(self.draft_btn(
                format!("add-{kind}-{rel}"),
                name,
                false,
                cx,
                move |d, w, cx| d.add(kind, rel, w, cx),
            ));
        }
        col = col.child(card.child(add));
        for (idx, gap) in d.gaps.iter().enumerate() {
            col = col.child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(t.warning)
                            .child(gap.clone()),
                    )
                    .child(self.draft_btn(
                        format!("clear-gap-{idx}"),
                        "已补齐",
                        false,
                        cx,
                        move |d, _, _| {
                            d.gaps.remove(idx);
                        },
                    )),
            );
        }
        let mut modes = row().child("保存范围");
        for (kind, name) in [
            ("partial", "可见部分"),
            ("selection", "选段"),
            ("preview", "预览"),
            ("full", "已核对正文"),
        ] {
            modes = modes.child(self.draft_btn(
                format!("scope-{kind}"),
                name,
                d.scope == kind,
                cx,
                move |d, _, _| d.scope = kind,
            ))
        }
        let pictures = d
            .parts
            .iter()
            .map(|p| p.images.len() + usize::from(p.block.kind == "image"))
            .sum::<usize>();
        let gaps = d.gaps.len() + d.parts.iter().filter(|p| p.block.kind == "gap").count();
        col=col.child(self.capture_field(&d.note)).child(modes).child(div().text_xs().text_color(t.fg_secondary)
            .child(format!("本次共 {count} 条    ·    {pictures} 张配图或占位    ·    {gaps} 处缺口    ·    点「目录」核对作者与顺序")));
        page.child(col).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext};

    fn post(who: &str, id: &str, parent: &str, rel: &str, text: &str) -> Block {
        Block {
            kind: "post".into(),
            author: who.into(),
            post_id: id.into(),
            parent_id: parent.into(),
            relation: rel.into(),
            text: text.into(),
            ..Default::default()
        }
    }

    #[gpui_kit::test]
    fn a_paragraph_filling_an_ordinary_gap_can_be_saved(cx: &mut TestAppContext) {
        let (ws, v, _root) = crate::tests::interaction::setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.open_captures(w, cx);
                s.start_discussion(w, cx);
                let d = s.capture.draft.as_mut().unwrap();
                d.fields
                    .text
                    .update(cx, |f, cx| f.set_value("前半段", w, cx));
                d.fields.author.update(cx, |f, cx| f.set_value("甲", w, cx));
                d.flush(cx);
                d.add("gap", "", w, cx);
            })
        });
        v.run_until_parked();
        let pos = v.debug_bounds("cap-fill-paragraph").unwrap().center();
        v.simulate_click(pos, Modifiers::default());
        v.run_until_parked();
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                let d = s.capture.draft.as_mut().unwrap();
                d.fields
                    .text
                    .update(cx, |f, cx| f.set_value("后半段", w, cx));
                s.save_composer(w, cx);
            })
        });
        v.run_until_parked();
        v.update(|_, cx| {
            let p = &ws.read(cx).capture;
            assert!(p.current.is_some(), "{}", p.status);
            let a = p.article();
            assert_eq!(a.blocks[1].kind, "paragraph");
            assert_eq!(a.blocks[1].text, "后半段");
            assert_eq!(a.blocks[1].author, "甲");
            assert_eq!(a.blocks[1].post_id, a.blocks[0].post_id);
        });
    }

    #[gpui_kit::test]
    fn fill_missing_post_after_an_unrelated_reply_and_recover_the_old_quote(
        cx: &mut TestAppContext,
    ) {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let (ws, v, _root) = crate::tests::interaction::setup(cx);
        let (db, old, anchor) = v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                let db = CaptureStore::open(&s.data_root).unwrap();
                let mut bytes = std::io::Cursor::new(Vec::new());
                image::DynamicImage::new_rgb8(10, 12)
                    .write_to(&mut bytes, image::ImageFormat::Png)
                    .unwrap();
                let old = db
                    .save(CaptureInput {
                        url: "https://x.com/example/status/987".into(),
                        platform: "x".into(),
                        author: "甲".into(),
                        scope: "full".into(),
                        blocks: vec![
                            post("甲", "A1", "", "original", "路线图"),
                            post("乙", "B", "A1", "reply", "夜里呢？"),
                            post("甲", "A3", "A2", "continuation", "12 点关门"),
                            Block {
                                kind: "image".into(),
                                post_id: "A3".into(),
                                image: STANDARD.encode(bytes.into_inner()),
                                text: "原路线图".into(),
                                ..Default::default()
                            },
                            post("甲", "A4", "A3", "continuation", "修正"),
                            post("丙", "C", "A4", "quote", "另一条路线"),
                        ],
                        ..Default::default()
                    })
                    .unwrap();
                let article = db.get(&old.source_id, None).unwrap();
                assert_eq!(article.blocks[2].kind, "gap");
                let posts = reader::Posts::new(&article);
                assert_eq!(
                    (0..article.blocks.len())
                        .filter(|&i| posts.visible(&article, i, true))
                        .collect::<Vec<_>>(),
                    [0, 2, 3, 4, 5]
                );
                let anchor = db
                    .cite(
                        &old.revision_id,
                        &[Span {
                            block: 3,
                            start: 0,
                            end: "12 点".len(),
                        }],
                    )
                    .unwrap();
                db.confirm_citation(&anchor.id).unwrap();
                s.open_captures(w, cx);
                s.read_capture(&old.source_id, None, vec![], w, cx);
                (db, old, anchor)
            })
        });
        v.run_until_parked();
        for id in ["cap-supplement", "cap-fill-continuation"] {
            if id == "cap-fill-continuation" {
                assert!(v.debug_bounds("cap-fill-paragraph").is_none());
            }
            let location = v.debug_bounds(id).expect(id).center();
            v.simulate_click(location, Modifiers::default());
            v.run_until_parked();
        }
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                let d = s.capture.draft.as_mut().unwrap();
                assert_eq!(d.index, 2);
                assert_eq!(d.parts[2].block.post_id, "A2");
                assert_eq!(d.parts[2].block.parent_id, "A1");
                assert_eq!(d.parts[2].block.author, "甲");
                d.fields
                    .text
                    .update(cx, |f, cx| f.set_value("仅夏季", w, cx));
                d.flush(cx);
                d.edit(3, w, cx);
                d.fields
                    .text
                    .update(cx, |f, cx| f.set_value("10 点关门", w, cx));
                d.scope = "full";
            })
        });
        v.run_until_parked();
        for id in [
            "cap-change-kind",
            "cap-relation-continuation",
            "cap-save-draft",
        ] {
            let location = v.debug_bounds(id).expect(id).center();
            v.simulate_click(location, Modifiers::default());
            v.run_until_parked();
        }
        v.update(|_, cx| {
            let s = ws.read(cx);
            assert!(s.capture.page == Page::Read, "{}", s.capture.status);
            let a = s.capture.article();
            assert_eq!(a.summary.source_id, old.source_id);
            assert_ne!(a.summary.revision_id, old.revision_id);
            assert_eq!(a.blocks[3].text, "10 点关门");
            assert_eq!(a.blocks[3].relation, "continuation");
            assert_eq!(a.summary.scope, "full");
            assert_eq!(a.summary.saved_images, 1);
            assert_eq!(a.blocks[4].author, "甲");
            let (old, exact) = db.resolve(&anchor.id).unwrap();
            assert_eq!(exact.quote, "12 点");
            assert_eq!(old.blocks[3].text, "12 点关门");
            assert_eq!(old.blocks[4].image, a.blocks[4].image);
        });
    }

    #[gpui_kit::test]
    fn discard_or_correct_a_new_thread_without_touching_other_drafts(cx: &mut TestAppContext) {
        let (ws, v, _root) = crate::tests::interaction::setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.open_captures(w, cx);
                s.collect_form(w, cx);
                s.capture_back(w, cx);
                s.start_discussion(w, cx);
                let d = s.capture.draft.as_mut().unwrap();
                d.fields
                    .text
                    .update(cx, |f, cx| f.set_value("原始观点", w, cx));
                d.fields.author.update(cx, |f, cx| f.set_value("甲", w, cx));
                d.flush(cx);
                d.add("post", "continuation", w, cx);
                d.fields.author.update(cx, |f, cx| f.set_value("乙", w, cx));
                d.fields
                    .text
                    .update(cx, |f, cx| f.set_value("另一个人的意见", w, cx));
                s.save_composer(w, cx);
                assert!(s.capture.status.contains("作者"));
            })
        });
        v.run_until_parked();
        v.simulate_keystrokes("escape");
        v.run_until_parked();
        v.update(|_, cx| {
            let p = &ws.read(cx).capture;
            assert!(p.draft.is_some());
            assert_eq!(p.confirm, Some("discard-draft"));
        });
        v.simulate_keystrokes("escape");
        v.run_until_parked();
        v.update(|_, cx| {
            let p = &ws.read(cx).capture;
            assert!(p.draft.is_none());
            assert!(p.form.is_some());
            assert!(p.rows.is_empty());
        });
    }
}
