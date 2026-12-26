use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Read;

struct PickedImage {
    path: PathBuf,
    owner: Option<&'static str>,
}

pub(super) struct Form {
    url: Entity<InputState>,
    title: Entity<InputState>,
    author: Entity<InputState>,
    note: Entity<InputState>,
    body: Entity<TextareaState>,
    repost: Entity<InputState>,
    reposter: Entity<InputState>,
    published: Entity<InputState>,
    gap: Entity<InputState>,
    scope: &'static str,
    images: Vec<PickedImage>,
    id: String,
}

fn links(s: &str) -> Vec<String> {
    let mut links = vec![];
    let mut rest = s;
    while let Some(i) = rest.find("http") {
        rest = &rest[i..];
        if !rest.starts_with("https://") && !rest.starts_with("http://") {
            rest = &rest[4..];
            continue;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || "。，；）《》【】、“”".contains(c))
            .unwrap_or(rest.len());
        links.push(rest[..end].trim_end_matches([',', ';']).to_owned());
        if links.len() > 1 {
            break;
        }
        rest = &rest[end..];
    }
    links
}

/// Sharing captions belong to the collector. Treat a single pasted line
/// containing a URL conservatively until the user separates the original.
fn split_share(url: &mut String, body: &mut String, note: &mut String) -> Result<(), &'static str> {
    let from_body = url.is_empty();
    let raw = if from_body { body.trim() } else { url.trim() };
    let urls = links(raw);
    if urls.len() > 1 {
        return Err("检测到多个链接，请把主链接单独填入来源栏");
    }
    if let Some(link) = urls.first() {
        if !from_body || !raw.contains('\n') {
            let caption = raw.replacen(link, "", 1);
            if !caption.trim().is_empty() {
                *note = format!("{}\n{}", caption.trim(), note).trim().to_owned();
            }
            if from_body {
                body.clear()
            }
            *url = link.clone();
        }
    } else if !from_body {
        return Err("请在来源栏填写 http 或 https 地址");
    }
    Ok(())
}
impl Form {
    fn new(w: &mut Window, cx: &mut Context<WriterWorkspace>) -> Self {
        let mut field = |ph: &'static str| cx.new(|cx| InputState::new(w, cx).placeholder(ph));
        let form = Self {
            url: field("原文链接（可选）"),
            title: field("标题 · 留空取首句"),
            author: field("原作者"),
            note: field("我的说明 · 为什么想留住这篇资料？"),
            repost: field("转发语（可选，与原文分开保存）"),
            reposter: field("转发人"),
            published: field("原文发布日期（可选）"),
            gap: field("缺少的上下文、图片或段落（可选）"),
            body: cx.new(|cx| {
                TextareaState::new(w, cx).placeholder("粘贴获准保存的正文或选段。只留链接可空。")
            }),
            scope: "selection",
            images: vec![],
            id: event_id(),
        };
        for field in [
            &form.url,
            &form.note,
            &form.repost,
            &form.reposter,
            &form.gap,
        ] {
            cx.subscribe(field, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify()
                }
            })
            .detach();
        }
        cx.subscribe(&form.body, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify()
            }
        })
        .detach();
        form
    }
    fn input(&self, cx: &Context<WriterWorkspace>) -> Result<CaptureInput, &'static str> {
        let mut url = self.url.read(cx).value().trim().to_owned();
        let mut body = self.body.read(cx).value().to_string();
        let mut note = self.note.read(cx).value().to_string();
        let author = self.author.read(cx).value().to_string();
        let repost = self.repost.read(cx).value();
        let gap = self.gap.read(cx).value();
        split_share(&mut url, &mut body, &mut note)?;
        if repost.trim().is_empty() {
            if self
                .images
                .iter()
                .any(|image| image.owner == Some("shared"))
            {
                return Err("还有转发配图，请填写转发语、移除图片或重新指定归属");
            }
            if !self.reposter.read(cx).value().trim().is_empty() {
                return Err("请填写转发语，或清空转发人");
            }
        }
        let mut gaps = vec![];
        if !gap.trim().is_empty() {
            gaps.push(gap.to_string())
        }
        let published = self.published.read(cx).value().to_string();
        let mut blocks = vec![];
        if !repost.trim().is_empty() {
            blocks.push(Block {
                kind: "post".into(),
                relation: "repost".into(),
                post_id: "shared".into(),
                parent_id: if body.trim().is_empty() {
                    String::new()
                } else {
                    "original".into()
                },
                text: repost.to_string(),
                author: self.reposter.read(cx).value().to_string(),
                ..Default::default()
            });
            if !body.trim().is_empty() {
                blocks.push(Block {
                    kind: "post".into(),
                    relation: "original".into(),
                    post_id: "original".into(),
                    author: author.clone(),
                    published: published.clone(),
                    text: body.clone(),
                    ..Default::default()
                })
            } else {
                gaps.push("只保存了转发语，原文未收录".into());
            }
        } else {
            blocks.extend(
                body.split("\n\n")
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| Block {
                        kind: "paragraph".into(),
                        text: p.into(),
                        ..Default::default()
                    }),
            );
        }
        if url.is_empty() && blocks.is_empty() && self.images.is_empty() {
            return Err("请输入正文或链接");
        }
        Ok(CaptureInput {
            request_id: self.id.clone(),
            url,
            title: self.title.read(cx).value().to_string(),
            author,
            note,
            blocks,
            published,
            gaps,
            scope: self.scope.into(),
            ..Default::default()
        })
    }
}
impl WriterWorkspace {
    pub(super) fn collect_form(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.capture.page = Page::Collect;
        self.capture.status.clear();
        let form = self.capture.form.get_or_insert_with(|| Form::new(w, cx));
        w.focus(&form.body.read(cx).focus_handle(cx), cx);
        cx.notify()
    }
    fn pick_capture_image(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation;
        let id = self.capture.form.as_ref().unwrap().id.clone();
        let task = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("添加图片".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = task.await else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                if generation == s.generation
                    && let Some(form) = &mut s.capture.form
                    && form.id == id
                {
                    form.images.extend(
                        paths
                            .into_iter()
                            .map(|path| PickedImage { path, owner: None }),
                    );
                    cx.notify()
                }
            });
        })
        .detach()
    }
    pub(super) fn save_form(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.capture.writing {
            return;
        }
        let form = self.capture.form.as_ref().unwrap();
        let mut input = match form.input(cx) {
            Ok(v) => v,
            Err(msg) => {
                self.capture.status = msg.into();
                cx.notify();
                return;
            }
        };
        let mut files = HashMap::new();
        if input.blocks.first().is_some_and(|b| b.relation == "repost") {
            // Put each picture directly after its post, also when the two
            // authors have identical display names or no display name at all.
            let posts = std::mem::take(&mut input.blocks);
            for post in posts {
                let id = post.post_id.clone();
                input.blocks.push(post);
                for image in &form.images {
                    if image.owner == Some(&id) {
                        files.insert(input.blocks.len(), image.path.clone());
                        input.blocks.push(Block {
                            kind: "image".into(),
                            post_id: id.clone(),
                            ..Default::default()
                        });
                    }
                }
            }
            if files.len() != form.images.len() {
                self.capture.status =
                    "请为每张图片选择所属的转发语或原帖。原帖配图需先填入原文".into();
                cx.notify();
                return;
            }
        } else {
            for image in &form.images {
                files.insert(input.blocks.len(), image.path.clone());
                input.blocks.push(Block {
                    kind: "image".into(),
                    ..Default::default()
                });
            }
        }
        self.submit_capture(input, files, None, w, cx);
    }
    pub(super) fn submit_capture(
        &mut self,
        mut input: CaptureInput,
        files: HashMap<usize, PathBuf>,
        source: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = self.capture.page;
        let db = self.capture.db();
        let generation = self.generation;
        self.capture.writing = true;
        self.capture.status = "正在写入本机资料库…".into();
        let task = cx.background_spawn(async move {
            let mut total = 0usize;
            for (index, block) in input.blocks.iter_mut().enumerate() {
                let path = if let Some(path) = files.get(&index) {
                    path.clone()
                } else if block.kind == "image" && !block.image.is_empty() {
                    db.image_path(&block.image)?
                } else {
                    continue;
                };
                if !path.symlink_metadata()?.is_file() {
                    return Err(StoreError::IntegrityFailed("请选择本机图片文件".into()));
                }
                let mut data = vec![];
                std::fs::File::open(&path)?
                    .take((12 << 20) + 1)
                    .read_to_end(&mut data)?;
                total += data.len();
                if data.len() > 12 << 20 || total > 64 << 20 || data.is_empty() {
                    return Err(StoreError::IntegrityFailed("图片为空或超出大小限制".into()));
                }
                block.image = STANDARD.encode(data);
            }
            match source {
                Some(source) => db.supplement(&source, input),
                None => db.save(input),
            }
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                this.update(cx, |s, cx| {
                    if s.generation != generation {
                        return;
                    }
                    s.capture.writing = false;
                    match result {
                        Ok(r) => {
                            if page == Page::Compose {
                                s.capture.draft = None;
                            } else {
                                s.capture.form = None;
                            }
                            s.capture.last_event = Some(r.request_id);
                            s.invalidate_quick_open();
                            if s.overlay == OverlayMode::Capture && s.capture.page == page {
                                s.read_capture(&r.source_id, Some(r.revision_id), vec![], w, cx);
                                s.capture.status = if r.duplicate {
                                    "已收藏过 · 复用原版本"
                                } else {
                                    "已保存到本机"
                                }
                                .into();
                            } else if s.overlay == OverlayMode::Capture
                                && s.capture.page == Page::Inbox
                            {
                                s.reload_captures(cx);
                            }
                        }
                        Err(e) => s.capture.status = format!("未保存 · {e}"),
                    }
                    cx.notify()
                })
            });
        })
        .detach();
        cx.notify()
    }
    pub(super) fn render_collect(&self, cx: &mut Context<Self>) -> AnyElement {
        let form = self.capture.form.as_ref().unwrap();
        let theme = self.theme();
        let mut modes = div().flex().flex_wrap().items_center().gap(px(6.));
        for (id, label) in [
            ("selection", "选段"),
            ("partial", "可见部分"),
            ("full", "已核对正文"),
            ("preview", "预览"),
        ] {
            modes = modes.child(
                self.cap_btn(id, label, form.scope == id, cx, move |s, _, cx| {
                    s.capture.form.as_mut().unwrap().scope = id;
                    cx.notify()
                }),
            );
        }
        let mut result = div()
            .id("capture-form")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .p(px(18.));
        let mut form_ui = div()
            .w_full()
            .max_w(px(670.))
            .flex()
            .flex_col()
            .gap(px(11.))
            .flex_shrink_0()
            .child(div().text_xl().child("收集资料"))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.fg_secondary)
                    .child("只保存在本机。粘贴网址不会联网获取正文，分享文字可填在链接栏。"),
            )
            .child(self.capture_field(&form.url))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.capture_field(&form.title)),
                    )
                    .child(div().w(px(168.)).child(self.capture_field(&form.author))),
            )
            .child(modes)
            .child(
                Textarea::new(&form.body)
                    .h(px(156.))
                    .bg(theme.bg_dashboard)
                    .text_color(theme.fg_primary)
                    .border_color(theme.hairline),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.capture_field(&form.repost)),
                    )
                    .child(div().w(px(168.)).child(self.capture_field(&form.reposter))),
            )
            .child(self.capture_field(&form.published))
            .child(self.capture_field(&form.gap))
            .child(self.capture_field(&form.note));
        let hint = match form.input(cx) {
            Ok(input) if input.blocks.is_empty() && form.images.is_empty() => format!(
                "仅存链接 · 无离线正文    {}{}",
                short(&input.url, 62),
                if input.note.is_empty() {
                    ""
                } else {
                    "    ·    分享文字存入说明"
                }
            ),
            Ok(input) => format!(
                "准备保存 {} 个内容块    ·    {} 张本机图片    ·    {} 处缺口    {}",
                input.blocks.len(),
                form.images.len(),
                input.gaps.len(),
                short(&input.url, 50)
            ),
            Err(msg) => msg.into(),
        };
        form_ui = form_ui.child(div().text_xs().text_color(theme.fg_secondary).child(hint));
        for (i, image) in form.images.iter().enumerate() {
            let mut row = div().flex().items_center().gap(px(5.)).child(
                div().flex_1().min_w_0().truncate().child(
                    image
                        .path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                ),
            );
            if !form.repost.read(cx).value().trim().is_empty() || image.owner == Some("shared") {
                for (owner, label) in [("shared", "转发配图"), ("original", "原帖配图")] {
                    row = row.child(self.cap_btn(
                        format!("picture-{owner}-{i}"),
                        label,
                        image.owner == Some(owner),
                        cx,
                        move |s, _, cx| {
                            s.capture.form.as_mut().unwrap().images[i].owner = Some(owner);
                            cx.notify()
                        },
                    ));
                }
            }
            form_ui = form_ui.child(row.child(self.cap_btn(
                format!("remove-{i}"),
                "移除",
                false,
                cx,
                move |s, _, cx| {
                    s.capture.form.as_mut().unwrap().images.remove(i);
                    cx.notify()
                },
            )))
        }
        form_ui = form_ui.child(
            div()
                .flex()
                .gap(px(8.))
                .flex_wrap()
                .child(
                    self.cap_btn("pick-image", "添加图片", false, cx, |s, _, cx| {
                        s.pick_capture_image(cx)
                    }),
                )
                .child(self.cap_btn("reset", "清空", false, cx, |s, w, cx| {
                    s.capture.form = None;
                    s.collect_form(w, cx)
                }))
                .child(div().flex_1())
                .child(self.cap_btn("save", "保存到本机", true, cx, Self::save_form)),
        );
        result = result.child(form_ui);
        result.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_never_become_a_quoted_post() {
        for url_field in [false, true] {
            let mut url = String::new();
            let mut body = String::new();
            let mut note = "核对来源".to_string();
            let input = if url_field { &mut url } else { &mut body };
            *input = "来自微博，https://weibo.com/123/ABC。".into();
            split_share(&mut url, &mut body, &mut note).unwrap();
            assert_eq!(url, "https://weibo.com/123/ABC");
            assert!(body.is_empty());
            assert!(note.contains("来自微博") && note.contains("核对来源"));
        }
        let mut body = "a https://x.com/a/status/12，b https://t.cn/xy".to_owned();
        assert!(split_share(&mut String::new(), &mut body, &mut String::new()).is_err());
    }

    #[gpui_kit::test]
    fn input_separates_post_and_repost_and_declares_missing_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (ws, v, _root) = crate::tests::interaction::setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.open_captures(w, cx);
                s.collect_form(w, cx);
                let form = s.capture.form.as_mut().unwrap();
                form.scope = "full";
                for (input, text) in [
                    (&form.author, "甲"),
                    (&form.reposter, "乙"),
                    (&form.repost, "转发语"),
                    (&form.gap, "原图缺失"),
                    (&form.url, "https://weibo.com/132/Abc"),
                ] {
                    input.update(cx, |i, cx| i.set_value(text, w, cx));
                }
                form.body.update(cx, |i, cx| i.set_value("原话", w, cx));
            })
        });
        v.run_until_parked();
        v.simulate_keystrokes("ctrl-enter");
        v.run_until_parked();
        v.update(|_, cx| {
            let p = &ws.read(cx).capture;
            assert!(p.current.is_some(), "{}", p.status);
            let a = p.article();
            assert_eq!(a.summary.scope, "partial");
            assert_eq!(a.summary.platform, "weibo");
            assert_eq!(a.blocks[0].author, "乙");
            assert_eq!(a.blocks[1].author, "甲");
            assert_eq!(a.blocks[1].text, "原话");
            assert_eq!(a.gaps, ["原图缺失"]);
        });
    }

    #[gpui_kit::test]
    fn shared_pictures_require_attribution_and_follow_their_own_post(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (ws, v, _root) = crate::tests::interaction::setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.open_captures(w, cx);
                s.collect_form(w, cx);
                let path = s.data_root.join("test.png");
                image::DynamicImage::new_rgb8(10, 12).save(&path).unwrap();
                let form = s.capture.form.as_mut().unwrap();
                for (input, text) in [
                    (&form.author, "甲"),
                    (&form.reposter, "乙"),
                    (&form.repost, "转发语"),
                    (&form.url, "https://weibo.com/132/Abc"),
                ] {
                    input.update(cx, |i, cx| i.set_value(text, w, cx));
                }
                form.body.update(cx, |i, cx| i.set_value("原话", w, cx));
                form.images = vec![
                    PickedImage {
                        path: path.clone(),
                        owner: Some("original"),
                    },
                    PickedImage { path, owner: None },
                ];
                s.save_form(w, cx);
                assert!(s.capture.status.contains("所属"));
                assert!(s.capture.current.is_none() && !s.capture.writing);
                let form = s.capture.form.as_mut().unwrap();
                form.images[1].owner = Some("shared");
                form.repost.update(cx, |i, cx| i.set_value("", w, cx));
                assert!(matches!(form.input(cx), Err(msg) if msg.contains("转发配图")));
                form.repost.update(cx, |i, cx| i.set_value("转发语", w, cx));
                s.save_form(w, cx);
            })
        });
        v.run_until_parked();
        v.update(|_, cx| {
            let p = &ws.read(cx).capture;
            assert!(p.current.is_some(), "{}", p.status);
            let a = p.article();
            assert_eq!(a.blocks.len(), 4);
            assert_eq!(a.blocks[0].parent_id, a.blocks[2].post_id);
            for (i, author) in [(1, "乙"), (3, "甲")] {
                assert_eq!(a.blocks[i].kind, "image");
                assert_eq!(a.blocks[i].post_id, a.blocks[i - 1].post_id);
                assert_eq!(a.blocks[i].author, author);
            }
        });
    }
}
