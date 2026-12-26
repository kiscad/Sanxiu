//! Outline-first note sidebar. The index retains source offsets for navigation,
//! while each workspace owns the disclosure and scrolling state.
use gpui_kit::{
    Entity, IntoElement, Role, ScrollHandle,
    component::{
        input::{Input, InputState},
        scroll::ScrollableElement,
    },
    div,
    prelude::*,
    px, svg,
};
use std::rc::Rc;
use sanxiu_core::{
    ByteOffset, InlineSpanKind, ObjectKind, Selection, NoteSnapshot, StandardPageConfig,
    compute_note_statistics, compute_text_statistics, xl::parse_for_display,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarSection {
    Outline,
    Annotations,
    Elements,
    Tags,
}

impl SidebarSection {
    pub fn shortcut(key: &str) -> Option<Self> {
        match key {
            "1" | "!" | "3" | "#" => Some(Self::Outline),
            "4" | "$" => Some(Self::Elements),
            "5" | "%" => Some(Self::Annotations),
            _ => None,
        }
    }

    fn title(self, chinese: bool) -> &'static str {
        let (en, zh) = match self {
            Self::Outline => ("Outline", "大纲"),
            Self::Annotations => ("Annotations", "批注"),
            Self::Elements => ("In this note", "文内元素"),
            Self::Tags => ("Tags", "标签"),
        };
        if chinese { zh } else { en }
    }
}

#[derive(Default)]
pub struct SidebarState {
    collapsed: std::collections::HashSet<SidebarSection>,
    scroll: ScrollHandle,
    reveal: Option<SidebarSection>,
}

impl SidebarState {
    pub fn toggle(&mut self, section: SidebarSection) {
        if !self.collapsed.remove(&section) {
            self.collapsed.insert(section);
        }
    }

    pub fn reveal(&mut self, section: SidebarSection) {
        self.collapsed.remove(&section);
        self.reveal = Some(section);
    }

    pub fn reset_scroll(&self) {
        self.scroll.scroll_to_top_of_item(0);
    }
}

#[derive(Debug, Clone)]
pub enum DashboardAction {
    ToggleSection(SidebarSection),
    ToggleFavorite,
    RemoveKeyword(String),
    UndoKeyword,
    JumpToOffset(ByteOffset),
    EditKeyword(Option<String>),
    FilterKeyword(String),
    CommitKeyword,
    CancelKeyword,
    Aggregate,
}

pub struct DashboardProps<'a> {
    pub state: &'a mut SidebarState,
    pub index: &'a DashboardIndex,
    pub snapshot: &'a NoteSnapshot,
    pub selection: Selection,
    pub keywords: &'a [String],
    pub theme: crate::theme::WriterTheme,
    pub chinese: bool,
    pub scope: String,
    pub aggregate_action: &'static str,
    pub aggregate_result: Option<String>,
    pub keyword_input: Option<Entity<InputState>>,
    pub can_undo: bool,
    pub feedback: &'a str,
}

pub fn render_dashboard_panel<
    F: Fn(DashboardAction, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
>(
    props: DashboardProps<'_>,
    on_action: F,
) -> impl IntoElement + use<F> {
    use DashboardAction::*;
    use SidebarSection::*;
    let t = props.theme;
    let tr = |en: &'static str, zh: &'static str| if props.chinese { zh } else { en };
    let cb = Rc::new(on_action);
    let button = |id: String, name: String, action: DashboardAction| {
        let cb = cb.clone();
        let selector = id.clone();
        div()
            .id(gpui_kit::ElementId::Name(id.into()))
            .debug_selector(move || selector.clone())
            .role(Role::Button)
            .aria_label(name)
            .tab_index(0)
            .px(px(6.))
            .py(px(5.))
            .min_w_0()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(t.bg_button_hover))
            .focus(move |s| {
                s.bg(t.active_selection_bg)
                    .text_color(t.active_selection_fg)
            })
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                cb(action.clone(), w, cx);
            })
    };
    let chip = |id: String, title: String, action: DashboardAction| {
        let name = match &action {
            EditKeyword(Some(keyword)) | RemoveKeyword(keyword) => format!("{title} {keyword}"),
            FilterKeyword(keyword) => format!("{} {keyword}", tr("Filter by", "按标签筛选")),
            _ => title.clone(),
        };
        button(id, name, action)
            .bg(t.bg_button)
            .child(div().truncate().child(title))
    };
    let row = || div().flex().items_center().gap(px(4.)).min_w_0();
    let index = props.index;
    let mut body = div()
        .id("note-sections")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&props.state.scroll)
        .pr(px(4.));
    let reveal = props.state.reveal.take();
    for (position, section) in index.sections().enumerate() {
        if reveal == Some(section) {
            props.state.scroll.scroll_to_top_of_item(position);
        }
        let title = section.title(props.chinese);
        let entries = match section {
            Outline => &index.outline,
            Annotations => &index.annotations,
            Elements => &index.elements,
            Tags => &[][..],
        };
        let count = if section == Tags {
            props.keywords.len()
        } else {
            entries.len()
        };
        let expanded = !props.state.collapsed.contains(&section);
        let heading = button(
            format!("note-{section:?}"),
            title.into(),
            ToggleSection(section),
        )
        .aria_expanded(expanded)
        .flex()
        .items_center()
        .gap(px(6.))
        .text_sm()
        .text_color(t.fg_heading)
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .child(
            svg()
                .path(if expanded {
                    "icons/chevron-down.svg"
                } else {
                    "icons/chevron-right.svg"
                })
                .size(px(14.))
                .text_color(t.fg_secondary),
        )
        .child(div().flex_1().child(title))
        .when(count > 0, |header| {
            header.child(div().text_xs().child(count.to_string()))
        });
        let mut block = div()
            .py(px(7.))
            .border_t_1()
            .border_color(t.hairline)
            .child(heading);
        if expanded && section == Tags {
            for (i, kw) in props.keywords.iter().enumerate() {
                block = block.child(
                    row()
                        .mt(px(5.))
                        .child(
                            chip(
                                format!("dash-kw-{i}"),
                                kw.clone(),
                                FilterKeyword(kw.clone()),
                            )
                            .flex_1()
                            .text_color(t.accent),
                        )
                        .child(chip(
                            format!("dash-kw-edit-{i}"),
                            tr("Edit", "编辑").into(),
                            EditKeyword(Some(kw.clone())),
                        ))
                        .child(chip(
                            format!("dash-kw-remove-{i}"),
                            tr("Remove", "移除").into(),
                            RemoveKeyword(kw.clone()),
                        )),
                );
            }
            if let Some(input) = props.keyword_input.as_ref() {
                block = block
                    .child(Input::new(input).aria_label(tr("Tag", "标签")))
                    .child(
                        row()
                            .mt(px(5.))
                            .child(chip(
                                "dash-kw-save".into(),
                                tr("Apply", "确定").into(),
                                CommitKeyword,
                            ))
                            .child(chip(
                                "dash-kw-cancel".into(),
                                tr("Cancel", "取消").into(),
                                CancelKeyword,
                            )),
                    );
            } else {
                block = block.child(
                    row()
                        .mt(px(5.))
                        .flex_wrap()
                        .child(
                            chip(
                                "dash-add-kw".into(),
                                tr("+ Tag", "＋ 标签").into(),
                                EditKeyword(None),
                            )
                            .text_color(t.accent),
                        )
                        .when(props.can_undo, |row| {
                            row.child(chip(
                                "dash-kw-undo".into(),
                                tr("Undo", "撤销").into(),
                                UndoKeyword,
                            ))
                        }),
                );
            }
        } else if expanded {
            if entries.is_empty() {
                block = block.child(
                    div()
                        .pl(px(7.))
                        .py(px(5.))
                        .text_color(t.fg_muted)
                        .child(tr("Use # for a heading.", "用 # 添加标题。")),
                );
            }
            let current = entries
                .iter()
                .rposition(|e| e.offset <= props.selection.head);
            for (i, entry) in entries.iter().enumerate() {
                let indent = f32::from(entry.depth.min(6)) * 9.;
                let active = current == Some(i)
                    && (section == Outline || entry.offset == props.selection.head);
                let link = button(
                    format!("note-{section:?}-{i}"),
                    entry.title.clone(),
                    JumpToOffset(entry.offset),
                )
                .when(active, |link| {
                    link.bg(t.inactive_sheet_bg)
                        .text_color(t.accent)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                })
                .child(div().truncate().child(entry.title.clone()));
                block = block.child(div().pl(px(indent)).child(link));
            }
        }
        body = body.child(block);
    }
    let stats = &index.stats;
    let words = tr("words", "字词");
    let chars = tr("chars", "字符");
    let mut footer = div()
        .border_t_1()
        .border_color(t.hairline)
        .pt(px(9.))
        .flex_shrink_0()
        .text_color(t.fg_secondary)
        .child(format!(
            "{} {words} · {} {chars}",
            stats.words, stats.chars_with_spaces
        ));
    if let Some(sel) = index
        .source
        .get(props.selection.ordered_usize())
        .filter(|v| !v.is_empty())
    {
        let s = compute_text_statistics(sel, StandardPageConfig::default());
        footer = footer.child(format!(
            "{} · {} {words} · {} {chars}",
            tr("Selection", "选区"),
            s.words,
            s.chars_with_spaces
        ));
    }
    footer = footer.child(
        button(
            "note-aggregate".into(),
            props.aggregate_action.into(),
            Aggregate,
        )
        .mt(px(3.))
        .text_color(t.accent)
        .child(props.aggregate_action),
    );
    if let Some(result) = props.aggregate_result {
        footer = footer.child(result);
    }
    let fav_label = if props.snapshot.favorite {
        tr("Remove from favorites", "取消收藏")
    } else {
        tr("Add to favorites", "加入收藏")
    };
    div()
        .id("pane-dashboard")
        .role(Role::Group)
        .aria_label(tr("Note sidebar", "笔记侧栏"))
        .size_full()
        .min_h_0()
        .min_w_0()
        .bg(t.bg_dashboard)
        .text_color(t.fg_primary)
        .px(px(10.))
        .py(px(11.))
        .flex()
        .flex_col()
        .text_xs()
        .child(
            row()
                .mb(px(9.))
                .flex_shrink_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(t.fg_secondary)
                        .child(props.scope),
                )
                .child(
                    button("dash-toggle-fav".into(), fav_label.into(), ToggleFavorite)
                        .text_sm()
                        .text_color(if props.snapshot.favorite {
                            t.accent
                        } else {
                            t.fg_muted
                        })
                        .child(if props.snapshot.favorite {
                            "★"
                        } else {
                            "☆"
                        }),
                ),
        )
        .when(!props.feedback.is_empty(), |panel| {
            panel.child(div().text_color(t.danger).child(props.feedback.to_string()))
        })
        .child(body.vertical_scrollbar(&props.state.scroll))
        .child(footer)
}

#[derive(Debug)]
struct Entry {
    offset: ByteOffset,
    depth: u8,
    title: String,
}

/// Reuse the same index across tab, selection and focus changes. This also
/// preserves source coordinates when two sections have identical labels.
pub struct DashboardIndex {
    pub id: sanxiu_core::NoteId,
    pub revision: sanxiu_core::Revision,
    pub chinese: bool,
    pub title: String,
    stats: sanxiu_core::TextStatistics,
    source: String,
    outline: Vec<Entry>,
    annotations: Vec<Entry>,
    elements: Vec<Entry>,
}
impl DashboardIndex {
    fn sections(&self) -> impl Iterator<Item = SidebarSection> + '_ {
        use SidebarSection::*;
        [Outline, Annotations, Elements, Tags]
            .into_iter()
            .filter(|section| match section {
                Outline | Tags => true,
                Annotations => !self.annotations.is_empty(),
                Elements => !self.elements.is_empty(),
            })
    }

    pub fn new(snapshot: &NoteSnapshot, chinese: bool) -> Self {
        use sanxiu_core::BlockKind;
        let parsed = parse_for_display(snapshot);
        let source = snapshot.text_string();
        let tr = |en: &'static str, zh: &'static str| if chinese { zh } else { en };
        let title = if source.trim().is_empty() {
            ""
        } else {
            parsed.derived_title(&source)
        }
        .trim_start_matches('#')
        .trim();
        let title = crate::preview::link_labels(title)
            .0
            .chars()
            .take(90)
            .collect::<String>();
        let mut outline = vec![];
        let mut annotations = vec![];
        let mut elements = vec![];
        for h in &parsed.headings {
            outline.push(Entry {
                offset: ByteOffset(h.byte_range.start),
                depth: h.level.saturating_sub(1),
                title: crate::preview::link_labels(&h.title).0,
            });
        }
        let item = |label: &str, body: &str, offset| Entry {
            offset,
            depth: 0,
            title: format!(
                "{label}  {}",
                body.trim()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(140)
                    .collect::<String>()
            ),
        };
        for object in &snapshot.objects {
            let (list, label, value) = match &object.kind {
                ObjectKind::Image { caption, .. } => (&mut elements, tr("Image", "图片"), caption),
                ObjectKind::Video { caption, .. } => (&mut elements, tr("Video", "视频"), caption),
                ObjectKind::Table { caption, .. } => (&mut elements, tr("Table", "表格"), caption),
                ObjectKind::Equation { latex, .. } => {
                    (&mut elements, tr("Equation", "公式"), latex)
                }
                ObjectKind::Link { fallback_label, .. } => {
                    (&mut elements, tr("Link", "链接"), fallback_label)
                }
                ObjectKind::Footnote { body } => {
                    (&mut annotations, tr("Footnote", "脚注"), &body.source)
                }
                ObjectKind::Annotation { note } => {
                    (&mut annotations, tr("Note", "批注"), &note.source)
                }
            };
            list.push(item(label, value, object.start));
        }
        for block in &parsed.blocks {
            if matches!(
                block.kind,
                BlockKind::CodeBlock { .. } | BlockKind::RawSourceBlock
            ) || block.list.is_some_and(|line| line.code.is_some())
            {
                continue;
            }
            let line = &source[block.source_range.clone()];
            let offset = ByteOffset(block.source_range.start);
            if let Some(image) = crate::preview::parse_markdown_image_line(line) {
                let label = if image.alt.is_empty() {
                    &image.src
                } else {
                    &image.alt
                };
                elements.push(item(tr("Image", "图片"), label, offset));
                // The image label is not a second link.
                continue;
            }
            if block.kind == BlockKind::LineComment {
                annotations.push(item(tr("Comment", "注释"), line, offset));
            }
            for equation in
                sanxiu_core::xl::equation_spans(line, block.source_range.start, &block.spans)
            {
                elements.push(item(
                    tr("Equation", "公式"),
                    &source[equation.content_range],
                    ByteOffset(equation.full_range.start),
                ));
            }
            for span in &block.spans {
                let label = match span.kind {
                    // Plain Markdown links have no sidecar object. Bare XL
                    // brackets can be a task marker, so require a destination.
                    InlineSpanKind::Link { .. } if span.has_link_destination() => {
                        elements.push(item(
                            tr("Link", "链接"),
                            &source[span.content_range.clone()],
                            ByteOffset(span.full_range.start),
                        ));
                        continue;
                    }
                    InlineSpanKind::Annotation => tr("Note", "批注"),
                    InlineSpanKind::InlineComment => tr("Comment", "注释"),
                    InlineSpanKind::Highlight => tr("Highlight", "高亮"),
                    _ => continue,
                };
                annotations.push(item(
                    label,
                    &source[span.content_range.clone()],
                    ByteOffset(span.full_range.start),
                ));
            }
        }
        for items in [&mut annotations, &mut elements] {
            items.sort_by_key(|e| e.offset);
            items.dedup_by_key(|e| e.offset);
        }
        Self {
            id: snapshot.id.clone(),
            revision: snapshot.rev,
            chinese,
            title,
            stats: compute_note_statistics(snapshot, StandardPageConfig::default()),
            source,
            outline,
            annotations,
            elements,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sanxiu_core::{FolderId, InlineObject, ObjectId, NoteId, SubDocument};

    #[test]
    fn sidebar_index_omits_empty_sections_and_ignores_code() {
        use SidebarSection::*;
        let index = |source: &str| {
            let note = NoteSnapshot::new(NoteId("s".into()), FolderId("g".into()), source);
            DashboardIndex::new(&note, true)
        };
        let bare =
            index("# 复习\n- [x] 已做\n```\n[示例](a) $x$ ::标签::\n```\n- ```\n  $b$\n  ```");
        assert_eq!(bare.sections().collect::<Vec<_>>(), [Outline, Tags]);
        let source = "# 复习\n::例题:: $x^2$ [讲解](example.org)";
        let rich = index(source);
        assert_eq!(
            rich.sections().collect::<Vec<_>>(),
            [Outline, Annotations, Elements, Tags]
        );
        assert_eq!(rich.annotations.len(), 1);
        assert_eq!(rich.annotations[0].offset.0, source.find("::").unwrap());
        assert_eq!(rich.elements.len(), 2);
        assert_eq!(rich.elements[0].offset.0, source.find('$').unwrap());
        assert_eq!(rich.elements[1].offset.0, source.find('[').unwrap());
        for key in ["2", "@", "6", "^"] {
            assert_eq!(SidebarSection::shortcut(key), None);
        }
    }

    #[test]
    fn dashboard_entries_keep_distinct_heading_and_attachment_anchors() {
        let source = "# 重复\n## 重复\n注(fn)\n![diagram](a.jpg)\n```\n![literal](b.jpg)\n```\n";
        let mut sheet = NoteSnapshot::new(NoteId("s".into()), FolderId("g".into()), source);
        let note = source.find("(fn)").unwrap();
        sheet.objects.push(InlineObject {
            id: ObjectId("note".into()),
            start: ByteOffset(note),
            end: ByteOffset(note + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument {
                    source: "备注".into(),
                    objects: vec![],
                },
            },
        });
        let index = DashboardIndex::new(&sheet, true);
        assert_eq!(index.outline.len(), 2);
        assert_ne!(index.outline[0].offset, index.outline[1].offset);
        assert_eq!(index.outline[1].depth, 1);
        assert_eq!(index.elements.len(), 1);
        assert_eq!(index.elements[0].offset.0, source.find("![").unwrap());
        assert_eq!(index.annotations.len(), 1);
        assert_eq!(index.annotations[0].offset.0, note);
        assert!(index.annotations[0].title.contains("备注"));
    }
}
