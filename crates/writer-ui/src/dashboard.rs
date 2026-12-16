//! D01-D06 Right-hand Dashboard panel model and interactive GPUI renderer.
//! Supports toggling Favorite/Material, adding Keywords, clicking Outline headings to jump caret,
//! setting Writing Goals (Progress), and inspecting Annotations/Suggestions.

use gpui_kit::{
    Entity, IntoElement, MouseButton, Role,
    component::{
        input::{Input, InputState},
        scroll::ScrollableElement,
    },
    div,
    prelude::*,
    px,
};
use std::rc::Rc;
use writer_core::{
    ByteOffset, GoalDirection, GoalProgress, GoalUnit, InlineSpanKind, ObjectKind,
    ProofreadSuggestion, Selection, SheetSnapshot, StandardPageConfig, WritingGoal,
    compute_sheet_statistics, compute_text_statistics, parse_xl,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DashboardTab {
    #[default]
    Overview,
    Progress,
    Outline,
    Attachments,
    Annotations,
    Suggestions,
}

impl DashboardTab {
    pub const ALL: [Self; 6] = [
        Self::Overview,
        Self::Progress,
        Self::Outline,
        Self::Attachments,
        Self::Annotations,
        Self::Suggestions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Progress => "Progress",
            Self::Outline => "Outline",
            Self::Attachments => "Attachments",
            Self::Annotations => "Annotations",
            Self::Suggestions => "Suggestions",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Overview => "◉",
            Self::Progress => "◔",
            Self::Outline => "≡",
            Self::Attachments => "📎",
            Self::Annotations => "✎",
            Self::Suggestions => "✓",
        }
    }
}

/// Interactive actions triggered from inside the Dashboard panel.
#[derive(Debug, Clone)]
pub enum DashboardAction {
    SelectTab(DashboardTab),
    ToggleFavorite,
    ToggleMaterial,
    AddQuickKeyword(String),
    RemoveKeyword(String),
    UndoKeyword,
    JumpToOffset(ByteOffset),
    AdjustGoalWords(isize),
    CycleGoalDirection,
    EditKeyword(Option<String>),
    FilterKeyword(String),
    CommitKeyword,
    CancelKeyword,
    ResetGoal,
    IgnoreSuggestion(ProofreadSuggestion),
    ApplySuggestion(ProofreadSuggestion),
    Aggregate,
}

/// Snapshot of data rendered in the right-hand Dashboard.
pub struct DashboardProps<'a> {
    pub active_tab: DashboardTab,
    pub index: &'a DashboardIndex,
    pub snapshot: &'a SheetSnapshot,
    pub selection: Selection,
    pub keywords: &'a [String],
    pub suggestions: &'a [ProofreadSuggestion],
    pub goal_words: usize,
    pub goal_direction: GoalDirection,
    pub theme: crate::theme::WriterTheme,
    pub chinese: bool,
    pub scope: String,
    pub aggregate_action: &'static str,
    pub aggregate_result: Option<String>,
    pub keyword_input: Option<Entity<InputState>>,
    pub can_undo: bool,
    pub feedback: &'a str,
    pub has_goal: bool,
}

pub fn render_dashboard_panel<
    F: Fn(DashboardAction, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
>(
    props: DashboardProps<'_>,
    on_action: F,
) -> impl IntoElement + use<F> {
    use DashboardAction::*;
    let t = props.theme;
    let tr = |en: &'static str, zh: &'static str| if props.chinese { zh } else { en };
    let cb = Rc::new(on_action);
    let chip = |id: String, title: String, action: DashboardAction, active: bool| {
        let cb = cb.clone();
        let name = match &action {
            SelectTab(tab) => tab.translated(props.chinese).to_owned(),
            EditKeyword(Some(keyword)) | RemoveKeyword(keyword) => format!("{title} {keyword}"),
            FilterKeyword(keyword) => format!("{} {keyword}", tr("Filter by", "按关键词筛选")),
            _ => title.clone(),
        };
        div()
            .id(gpui_kit::ElementId::Name(id.into()))
            .role(Role::Button)
            .aria_label(name)
            .px(px(6.))
            .py(px(4.))
            .min_w_0()
            .rounded(px(6.))
            .cursor_pointer()
            .bg(if active {
                t.active_selection_bg
            } else {
                t.bg_button
            })
            .text_color(if active {
                t.active_selection_fg
            } else {
                t.fg_primary
            })
            .hover(move |s| if active { s } else { s.bg(t.bg_button_hover) })
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                cx.stop_propagation();
                cb(action.clone(), w, cx);
            })
            .child(div().text_ellipsis().child(title))
    };
    let row = || div().flex().items_center().gap(px(4.)).min_w_0();
    let section = |s: &'static str| {
        div()
            .pt(px(6.))
            .text_color(t.fg_secondary)
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .child(s)
    };
    let mut bar = row()
        .flex_shrink_0()
        .pb(px(8.))
        .border_b_1()
        .border_color(t.hairline);
    for tab in DashboardTab::ALL {
        bar = bar.child(
            chip(
                format!("dash-tab-{tab:?}"),
                tab.icon().into(),
                SelectTab(tab),
                props.active_tab == tab,
            )
            .flex_1()
            .flex()
            .text_sm()
            .items_center()
            .justify_center(),
        );
    }
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(7.))
        .pt(px(8.))
        .text_xs()
        .min_w_0();
    if !props.feedback.is_empty() {
        body = body.child(
            div()
                .text_color(t.fg_secondary)
                .child(props.feedback.to_string()),
        );
    }
    let stats = &props.index.stats;
    let sheet = props.snapshot;
    let pct = stats
        .words
        .saturating_mul(100)
        .checked_div(props.goal_words)
        .unwrap_or(0);
    if matches!(
        props.active_tab,
        DashboardTab::Overview | DashboardTab::Progress
    ) {
        let value = format!(
            "{} / {} {}",
            stats.words,
            props.goal_words,
            tr("words", "字词")
        );
        body = body
            .child(
                row()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(value),
                    )
                    .child(format!("{pct}%")),
            )
            .child(
                div()
                    .w_full()
                    .h(px(5.))
                    .rounded(px(3.))
                    .bg(t.bg_button)
                    .child(
                        div()
                            .h(px(5.))
                            .rounded(px(3.))
                            .w(gpui_kit::relative(pct.min(100) as f32 / 100.))
                            .bg(t.accent),
                    ),
            );
        if let Some(sel) = props
            .index
            .source
            .get(props.selection.ordered_usize())
            .filter(|v| !v.is_empty())
        {
            let s = compute_text_statistics(sel, StandardPageConfig::default());
            body = body.child(format!(
                "{} · {} {} · {} {}",
                tr("Selection", "选区"),
                s.words,
                tr("words", "字词"),
                s.chars_with_spaces,
                tr("characters", "字符")
            ));
        }
    }
    match props.active_tab {
        DashboardTab::Overview => {
            body = body
                .child(
                    row()
                        .flex_wrap()
                        .child(chip(
                            "dash-toggle-fav".into(),
                            tr("★ Favorite", "★ 收藏").into(),
                            ToggleFavorite,
                            sheet.favorite,
                        ))
                        .child(chip(
                            "dash-toggle-mat".into(),
                            tr("Material", "素材").into(),
                            ToggleMaterial,
                            sheet.material,
                        )),
                )
                .child(section(tr("Keywords", "关键词")));
            if props.keywords.is_empty() {
                body = body.child(div().text_color(t.fg_muted).child(tr(
                    "Add a keyword to filter sheets.",
                    "添加关键词后，可点击关键词筛选稿件。",
                )));
            }
            for (i, kw) in props.keywords.iter().enumerate() {
                body = body.child(
                    row()
                        .child(
                            chip(
                                format!("dash-kw-{i}"),
                                kw.clone(),
                                FilterKeyword(kw.clone()),
                                false,
                            )
                            .flex_1(),
                        )
                        .child(chip(
                            format!("dash-kw-edit-{i}"),
                            tr("Edit", "编辑").into(),
                            EditKeyword(Some(kw.clone())),
                            false,
                        ))
                        .child(chip(
                            format!("dash-kw-remove-{i}"),
                            tr("Remove", "移除").into(),
                            RemoveKeyword(kw.clone()),
                            false,
                        )),
                );
            }
            if let Some(input) = props.keyword_input {
                body = body.child(Input::new(&input)).child(
                    row()
                        .child(chip(
                            "dash-kw-save".into(),
                            tr("Apply", "确定").into(),
                            CommitKeyword,
                            true,
                        ))
                        .child(chip(
                            "dash-kw-cancel".into(),
                            tr("Cancel", "取消").into(),
                            CancelKeyword,
                            false,
                        )),
                );
            } else {
                let mut keys = row().flex_wrap().child(chip(
                    "dash-add-kw".into(),
                    tr("+ Keyword", "+ 关键词").into(),
                    EditKeyword(None),
                    false,
                ));
                if !props
                    .keywords
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case("draft"))
                {
                    keys = keys.child(chip(
                        "dash-draft".into(),
                        "+ Draft".into(),
                        AddQuickKeyword("Draft".into()),
                        false,
                    ));
                }
                if props.can_undo {
                    keys = keys.child(chip(
                        "dash-kw-undo".into(),
                        tr("Undo", "撤销").into(),
                        UndoKeyword,
                        false,
                    ));
                }
                body = body.child(keys);
            }
        }
        DashboardTab::Progress => {
            let goal = WritingGoal {
                unit: GoalUnit::Words,
                target: props.goal_words,
                direction: props.goal_direction,
                remaining_writing_days: 1,
            };
            let dir = match props.goal_direction {
                GoalDirection::About => tr("About", "约"),
                GoalDirection::AtMost => tr("At most", "至多"),
                GoalDirection::AtLeast => tr("At least", "至少"),
            };
            let status = match goal.evaluate(stats.words) {
                GoalProgress::DailyTarget { remaining: 0, .. } => {
                    tr("Goal reached", "已达目标").into()
                }
                GoalProgress::DailyTarget { remaining, .. } | GoalProgress::Due { remaining } => {
                    format!("{remaining} {}", tr("words remaining", "字词待完成"))
                }
                GoalProgress::RemainingQuota { quota_left } if quota_left < 0 => format!(
                    "{} {}",
                    quota_left.unsigned_abs(),
                    tr("over limit", "字词超出上限")
                ),
                GoalProgress::RemainingQuota { quota_left } => {
                    format!("{quota_left} {}", tr("words within limit", "字词可用"))
                }
            };
            body = body
                .child(status)
                .child(section(if props.has_goal {
                    tr("Sheet goal", "稿件目标")
                } else {
                    tr("Default goal", "默认目标")
                }))
                .child(
                    row()
                        .flex_wrap()
                        .child(chip(
                            "goal-dir-cycle".into(),
                            dir.into(),
                            CycleGoalDirection,
                            false,
                        ))
                        .child(chip(
                            "goal-minus".into(),
                            "−100".into(),
                            AdjustGoalWords(-100),
                            false,
                        ))
                        .child(chip(
                            "goal-plus".into(),
                            "+100".into(),
                            AdjustGoalWords(100),
                            false,
                        )),
                );
            if props.has_goal {
                body = body.child(chip(
                    "goal-reset".into(),
                    tr("Use default", "恢复默认目标").into(),
                    ResetGoal,
                    false,
                ));
            }
            body = body.child(section(tr("Sheet statistics", "稿件统计")));
            for (label, n) in [
                (tr("Characters", "含空格字符"), stats.chars_with_spaces),
                (
                    tr("Without spaces", "不含空格字符"),
                    stats.chars_without_spaces,
                ),
                (tr("Words", "字词"), stats.words),
                (tr("Sentences", "句子"), stats.sentences),
                (tr("Paragraphs", "段落"), stats.paragraphs),
                (tr("Lines", "行数"), stats.lines),
                (
                    tr("Pages (60 × 30)", "标准页 (60 × 30)"),
                    stats.standard_pages,
                ),
                (tr("Reading (s)", "阅读秒数"), stats.reading_avg_secs),
                (tr("Aloud (s)", "朗读秒数"), stats.reading_aloud_secs),
            ] {
                body = body.child(row().justify_between().child(label).child(n.to_string()));
            }
            body = body
                .child(chip(
                    "goal-aggregate".into(),
                    props.aggregate_action.into(),
                    Aggregate,
                    false,
                ))
                .child(
                    div()
                        .text_color(t.fg_muted)
                        .child(tr("Excludes material", "不含素材稿件")),
                );
            if let Some(result) = props.aggregate_result {
                body = body.child(result);
            }
        }
        DashboardTab::Suggestions => {
            body = body.child(div().text_color(t.fg_muted).child(tr(
                "Offline · spacing and punctuation",
                "离线检查 · 空格与标点",
            )));
            if props.suggestions.is_empty() {
                body = body.child(tr("No suggestions", "暂无建议"));
            }
            for item in props.suggestions {
                let snippet = |s: &str| s.replace(' ', "·");
                body = body
                    .child(chip(
                        format!("suggest-jump-{}", item.id),
                        format!(
                            "{}  {} → {}",
                            item.message,
                            snippet(&item.expected_snippet),
                            snippet(&item.replacement)
                        ),
                        JumpToOffset(ByteOffset(item.byte_start)),
                        false,
                    ))
                    .child(
                        row()
                            .child(chip(
                                format!("suggest-apply-{}", item.id),
                                tr("Apply", "采纳").into(),
                                ApplySuggestion(item.clone()),
                                false,
                            ))
                            .child(chip(
                                format!("suggest-ignore-{}", item.id),
                                tr("Ignore", "忽略").into(),
                                IgnoreSuggestion(item.clone()),
                                false,
                            )),
                    );
            }
        }
        _ => {}
    }
    let entries = match props.active_tab {
        DashboardTab::Outline | DashboardTab::Overview => Some((
            &props.index.outline,
            tr("Use # for a heading.", "用 # 添加标题。"),
        )),
        DashboardTab::Attachments => Some((
            &props.index.attachments,
            tr("Drop an image into the editor.", "拖入图片以添加附件。"),
        )),
        DashboardTab::Annotations => Some((
            &props.index.annotations,
            tr(
                "Add a comment or footnote in the editor.",
                "在正文中添加批注或脚注。",
            ),
        )),
        _ => None,
    };
    if let Some((entries, empty)) = entries {
        if props.active_tab == DashboardTab::Overview {
            body = body.child(section(tr("Outline", "大纲")));
        }
        if entries.is_empty() {
            body = body.child(div().text_color(t.fg_muted).child(empty));
        }
        let current = entries
            .iter()
            .rposition(|e| e.offset <= props.selection.head);
        for (i, entry) in entries.iter().enumerate() {
            let indent = f32::from(entry.depth.min(6)) * 9.;
            body = body.child(
                div().pl(px(indent)).child(
                    chip(
                        format!("dash-entry-{}-{i}", props.active_tab.label()),
                        entry.title.clone(),
                        JumpToOffset(entry.offset),
                        current == Some(i),
                    )
                    .w_full(),
                ),
            );
        }
    }
    div()
        .id("pane-dashboard")
        .size_full()
        .min_h_0()
        .min_w_0()
        .bg(t.bg_dashboard)
        .text_color(t.fg_primary)
        .p(px(11.))
        .flex()
        .flex_col()
        .child(bar)
        .child(section(props.active_tab.translated(props.chinese)).text_sm())
        .child(
            div()
                .text_xs()
                .text_color(t.fg_muted)
                .text_ellipsis()
                .child(props.scope),
        )
        .child(
            div()
                .id(gpui_kit::ElementId::Name(
                    format!(
                        "pane-dashboard-scroll-{}-{}",
                        sheet.id.0,
                        props.active_tab.label()
                    )
                    .into(),
                ))
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(body),
        )
}

impl DashboardTab {
    fn translated(self, zh: bool) -> &'static str {
        if !zh {
            return self.label();
        }
        match self {
            Self::Overview => "概览",
            Self::Progress => "进度",
            Self::Outline => "大纲",
            Self::Attachments => "附件",
            Self::Annotations => "批注",
            Self::Suggestions => "建议",
        }
    }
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
    pub id: writer_core::SheetId,
    pub revision: writer_core::Revision,
    pub chinese: bool,
    pub title: String,
    stats: writer_core::TextStatistics,
    source: String,
    outline: Vec<Entry>,
    annotations: Vec<Entry>,
    attachments: Vec<Entry>,
}
impl DashboardIndex {
    pub fn new(snapshot: &SheetSnapshot, chinese: bool) -> Self {
        use writer_core::BlockKind;
        let parsed = parse_xl(snapshot);
        let source = snapshot.text_string();
        let tr = |en: &'static str, zh: &'static str| if chinese { zh } else { en };
        let title = parsed
            .derived_title(&source)
            .trim_start_matches('#')
            .trim()
            .chars()
            .take(90)
            .collect::<String>();
        let mut outline = vec![];
        let mut annotations = vec![];
        let mut attachments = vec![];
        for h in &parsed.headings {
            outline.push(Entry {
                offset: ByteOffset(h.byte_range.start),
                depth: h.level.saturating_sub(1),
                title: h.title.clone(),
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
                ObjectKind::Image { caption, .. } => {
                    (&mut attachments, tr("Image", "图片"), caption)
                }
                ObjectKind::Video { caption, .. } => {
                    (&mut attachments, tr("Video", "视频"), caption)
                }
                ObjectKind::Table { caption, .. } => {
                    (&mut attachments, tr("Table", "表格"), caption)
                }
                ObjectKind::Equation { latex, .. } => {
                    (&mut attachments, tr("Equation", "公式"), latex)
                }
                ObjectKind::Link { fallback_label, .. } => {
                    (&mut attachments, tr("Link", "链接"), fallback_label)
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
            ) {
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
                attachments.push(item(tr("Image", "图片"), label, offset));
            }
            if block.kind == BlockKind::LineComment {
                annotations.push(item(tr("Comment", "注释"), line, offset));
            }
            for span in &block.spans {
                let label = match span.kind {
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
        for items in [&mut annotations, &mut attachments] {
            items.sort_by_key(|e| e.offset);
            items.dedup_by_key(|e| e.offset);
        }
        Self {
            id: snapshot.id.clone(),
            revision: snapshot.rev,
            chinese,
            title,
            stats: compute_sheet_statistics(snapshot, StandardPageConfig::default()),
            source,
            outline,
            annotations,
            attachments,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_core::{GroupId, InlineObject, ObjectId, SheetId, SubDocument};

    #[test]
    fn dashboard_entries_keep_distinct_heading_and_attachment_anchors() {
        let source = "# 重复\n## 重复\n注(fn)\n![diagram](a.jpg)\n```\n![literal](b.jpg)\n```\n";
        let mut sheet = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), source);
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
        assert_eq!(index.attachments.len(), 1);
        assert_eq!(index.attachments[0].offset.0, source.find("![").unwrap());
        assert_eq!(index.annotations.len(), 1);
        assert_eq!(index.annotations[0].offset.0, note);
        assert!(index.annotations[0].title.contains("备注"));
    }
}
