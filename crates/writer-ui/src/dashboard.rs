//! D01-D06 Right-hand Dashboard panel model and interactive GPUI renderer.
//! Supports toggling Favorite/Material, adding Keywords, clicking Outline headings to jump caret,
//! setting Writing Goals (Progress), and inspecting Annotations/Suggestions.

use gpui_kit::{
    IntoElement, MouseButton, component::scroll::ScrollableElement, div, prelude::*, px, rgb,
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
    JumpToOffset(ByteOffset),
    AdjustGoalWords(isize),
    CycleGoalDirection,
}

/// Snapshot of data rendered in the right-hand Dashboard.
pub struct DashboardProps<'a> {
    pub active_tab: DashboardTab,
    pub snapshot: &'a SheetSnapshot,
    pub selection: Selection,
    pub keywords: &'a [String],
    pub suggestions: &'a [ProofreadSuggestion],
    pub goal_words: usize,
    pub goal_direction: GoalDirection,
    pub dark_theme: bool,
}

pub fn render_dashboard_panel(
    props: DashboardProps<'_>,
    on_action: impl Fn(DashboardAction, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let theme = crate::theme::WriterTheme::for_mode(props.dark_theme);
    let bg = theme.bg_dashboard;
    let border = theme.hairline;
    let muted = theme.fg_muted;
    let chip_bg = theme.bg_button;

    // D01: Single-row compact icon tab bar with active tab title below (never wraps into 2 messy lines)
    let cb = Rc::new(on_action);
    let mut tab_bar = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(2.0))
        .pb(px(8.0))
        .border_b_1()
        .border_color(border);
    for tab in DashboardTab::ALL {
        let is_active = tab == props.active_tab;
        let cb_tab = cb.clone();
        tab_bar = tab_bar.child(
            div()
                .id(gpui_kit::ElementId::Name(
                    format!("dash-tab-{:?}", tab).into(),
                ))
                .flex_1()
                .py(px(4.0))
                .rounded(px(5.0))
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .bg(if is_active {
                    theme.active_selection_bg
                } else {
                    bg
                })
                .text_color(if is_active {
                    theme.active_selection_fg
                } else {
                    muted
                })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cb_tab(DashboardAction::SelectTab(tab), window, cx);
                })
                .child(tab.icon()),
        );
    }

    let stats = compute_sheet_statistics(props.snapshot, StandardPageConfig::default());
    let parsed = parse_xl(props.snapshot);
    let src = props.snapshot.text_string();

    let mut body = div().flex().flex_col().gap(px(8.0)).pt(px(8.0)).text_xs();

    match props.active_tab {
        DashboardTab::Overview => {
            let cb_fav = cb.clone();
            let cb_mat = cb.clone();
            let cb_kw = cb.clone();
            let kw_line = if props.keywords.is_empty() {
                "None".to_string()
            } else {
                props.keywords.join(" · ")
            };
            body = body
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("dash-toggle-fav")
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(if props.snapshot.favorite {
                                    rgb(0xfef08a).into()
                                } else {
                                    chip_bg
                                })
                                .text_color(if props.snapshot.favorite {
                                    rgb(0x854d0e).into()
                                } else {
                                    muted
                                })
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                    cb_fav(DashboardAction::ToggleFavorite, w, cx);
                                })
                                .child(if props.snapshot.favorite {
                                    "★ Favorited"
                                } else {
                                    "☆ Favorite"
                                }),
                        )
                        .child(
                            div()
                                .id("dash-toggle-mat")
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(if props.snapshot.material {
                                    rgb(0xdbeafe).into()
                                } else {
                                    chip_bg
                                })
                                .text_color(if props.snapshot.material {
                                    rgb(0x1d4ed8).into()
                                } else {
                                    muted
                                })
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                    cb_mat(DashboardAction::ToggleMaterial, w, cx);
                                })
                                .child(if props.snapshot.material {
                                    "Material ✓"
                                } else {
                                    "Mark Material"
                                }),
                        ),
                )
                .child(format!("Keywords: {kw_line}"))
                .child(
                    div().flex().gap(px(4.0)).child(
                        div()
                            .id("dash-kw-draft")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(chip_bg)
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                cb_kw(DashboardAction::AddQuickKeyword("Draft".into()), w, cx);
                            })
                            .child("+ Draft"),
                    ),
                )
                .child(format!(
                    "Words: {} · Characters: {}",
                    stats.words, stats.chars_with_spaces
                ))
                .child(format!("Revision: rev {}", props.snapshot.rev.0));
        }
        DashboardTab::Progress => {
            if !props.selection.is_collapsed() {
                let r = props.selection.ordered_usize();
                let sel_stats = compute_text_statistics(&src[r], StandardPageConfig::default());
                body = body.child(format!(
                    "Selection: {} words / {} chars",
                    sel_stats.words, sel_stats.chars_with_spaces
                ));
            }
            let goal = WritingGoal {
                unit: GoalUnit::Words,
                target: props.goal_words,
                direction: props.goal_direction,
                remaining_writing_days: 1,
            };
            let dir_label = match props.goal_direction {
                GoalDirection::About => "About",
                GoalDirection::AtLeast => "At least",
                GoalDirection::AtMost => "At most",
            };
            let pct = (stats.words * 100)
                .checked_div(props.goal_words)
                .unwrap_or(0)
                .min(100);
            let goal_status = match goal.evaluate(stats.words) {
                GoalProgress::DailyTarget { remaining: 0, .. } => "Goal reached!".to_string(),
                GoalProgress::DailyTarget { remaining, .. } => {
                    format!("{remaining} words remaining ({pct}%)")
                }
                GoalProgress::Due { remaining } => format!("Due · {remaining} remaining"),
                GoalProgress::RemainingQuota { quota_left } => format!("Quota left: {quota_left}"),
            };
            let cb_minus = cb.clone();
            let cb_plus = cb.clone();
            let cb_dir = cb.clone();
            body = body
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .id("goal-dir-cycle")
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(chip_bg)
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                    cb_dir(DashboardAction::CycleGoalDirection, w, cx);
                                })
                                .child(format!("{dir_label}: {} words", props.goal_words)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("goal-minus")
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(3.0))
                                        .bg(chip_bg)
                                        .cursor_pointer()
                                        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                            cb_minus(DashboardAction::AdjustGoalWords(-100), w, cx);
                                        })
                                        .child("-100"),
                                )
                                .child(
                                    div()
                                        .id("goal-plus")
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(3.0))
                                        .bg(chip_bg)
                                        .cursor_pointer()
                                        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                            cb_plus(DashboardAction::AdjustGoalWords(100), w, cx);
                                        })
                                        .child("+100"),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded(px(3.0))
                        .bg(chip_bg)
                        .child(
                            div()
                                .h(px(6.0))
                                .rounded(px(3.0))
                                .w(px((pct as f32 * 2.1).max(4.0)))
                                .bg(theme.accent),
                        ),
                )
                .child(goal_status)
                .child(format!(
                    "Characters (with spaces): {}",
                    stats.chars_with_spaces
                ))
                .child(format!(
                    "Characters (without spaces): {}",
                    stats.chars_without_spaces
                ))
                .child(format!("Words: {}", stats.words))
                .child(format!(
                    "Sentences: {} · Paragraphs: {}",
                    stats.sentences, stats.paragraphs
                ))
                .child(format!("Standard Pages (60×30): {}", stats.standard_pages))
                .child(format!(
                    "Reading Time: avg {}s / aloud {}s",
                    stats.reading_avg_secs, stats.reading_aloud_secs
                ));
        }
        DashboardTab::Outline => {
            if parsed.headings.is_empty() && props.snapshot.objects.is_empty() {
                body = body.child("No headings or objects in this sheet");
            } else {
                for (i, h) in parsed.headings.iter().enumerate() {
                    let indent = "  ".repeat(h.level.saturating_sub(1) as usize);
                    let jump_off = ByteOffset(h.byte_range.start);
                    let cb_jump = cb.clone();
                    body = body.child(
                        div()
                            .id(gpui_kit::ElementId::Name(format!("outline-h-{i}").into()))
                            .px(px(4.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                cb_jump(DashboardAction::JumpToOffset(jump_off), w, cx);
                            })
                            .child(format!("{indent}H{} {}", h.level, h.title)),
                    );
                }
                for (i, obj) in props.snapshot.objects.iter().enumerate() {
                    let jump_off = obj.start;
                    let cb_jump = cb.clone();
                    body = body.child(
                        div()
                            .id(gpui_kit::ElementId::Name(format!("outline-obj-{i}").into()))
                            .px(px(4.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                cb_jump(DashboardAction::JumpToOffset(jump_off), w, cx);
                            })
                            .child(format!("{} [{}]", obj.display_badge(), obj.id.0)),
                    );
                }
            }
        }
        DashboardTab::Attachments => {
            body = body
                .child(format!("Inline objects: {}", props.snapshot.objects.len()))
                .child("Sheet notes never appear in exported text");
        }
        DashboardTab::Annotations => {
            let mut count = 0usize;
            for block in &parsed.blocks {
                for span in &block.spans {
                    if matches!(
                        span.kind,
                        InlineSpanKind::Annotation | InlineSpanKind::InlineComment
                    ) {
                        count += 1;
                        let jump_off = ByteOffset(span.full_range.start);
                        let cb_jump = cb.clone();
                        body = body.child(
                            div()
                                .id(gpui_kit::ElementId::Name(
                                    format!("dash-ann-{count}").into(),
                                ))
                                .px(px(4.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                    cb_jump(DashboardAction::JumpToOffset(jump_off), w, cx);
                                })
                                .child(format!("#{count} {}", &src[span.content_range.clone()])),
                        );
                    }
                }
            }
            for obj in &props.snapshot.objects {
                if let ObjectKind::Footnote { body: sub } = &obj.kind {
                    count += 1;
                    let jump_off = obj.start;
                    let cb_jump = cb.clone();
                    body = body.child(
                        div()
                            .id(gpui_kit::ElementId::Name(
                                format!("dash-ann-fn-{count}").into(),
                            ))
                            .px(px(4.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                cb_jump(DashboardAction::JumpToOffset(jump_off), w, cx);
                            })
                            .child(format!("#{count} [Footnote] {}", sub.source)),
                    );
                }
            }
            if count == 0 {
                body = body.child("No annotations, comments, or footnotes");
            }
        }
        DashboardTab::Suggestions => {
            body = body.child(
                div()
                    .p(px(8.0))
                    .rounded(px(5.0))
                    .bg(chip_bg)
                    .text_color(muted)
                    .child("Offline Mode · No external grammar checker configured"),
            );
            let applicable: Vec<_> = props
                .suggestions
                .iter()
                .filter(|s| s.is_applicable(props.snapshot))
                .collect();
            if applicable.is_empty() {
                body = body.child("No pending suggestions for this revision");
            } else {
                for s in applicable {
                    body = body.child(format!(
                        "[{}] {} -> {} ({})",
                        s.category, s.expected_snippet, s.replacement, s.message
                    ));
                }
            }
        }
    }

    div()
        .id("pane-dashboard-scroll")
        .size_full()
        .min_h_0()
        .bg(bg)
        .p(px(12.0))
        .flex()
        .flex_col()
        .child(tab_bar)
        .child(
            div()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(muted)
                .pt(px(8.0))
                .child(props.active_tab.label().to_uppercase()),
        )
        .child(body)
        .overflow_y_scrollbar()
}
