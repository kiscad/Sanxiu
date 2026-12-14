//! D01-D06 Right-hand Dashboard panel model and GPUI renderer.
//! Tabs: Overview (D01), Progress (D02), Outline (D03), Attachments (D04),
//! Annotations (D05), and Suggestions (D06, strictly offline by default).

use gpui_kit::{IntoElement, MouseButton, div, prelude::*, px, rgb};
use writer_core::{
    InlineSpanKind, ObjectKind, ProofreadSuggestion, Selection, SheetSnapshot, StandardPageConfig,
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
            Self::Overview => "概览",
            Self::Progress => "进度",
            Self::Outline => "大纲",
            Self::Attachments => "附件",
            Self::Annotations => "批注",
            Self::Suggestions => "建议",
        }
    }
}

/// Snapshot of data rendered in the right-hand Dashboard (288px baseline width).
pub struct DashboardProps<'a> {
    pub active_tab: DashboardTab,
    pub snapshot: &'a SheetSnapshot,
    pub selection: Selection,
    pub keywords: &'a [String],
    pub suggestions: &'a [ProofreadSuggestion],
    pub dark_theme: bool,
}

pub fn render_dashboard_panel(
    props: DashboardProps<'_>,
    on_select_tab: impl Fn(DashboardTab, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let bg = if props.dark_theme {
        rgb(0x252a34)
    } else {
        rgb(0xf4f3ee)
    };
    let border = if props.dark_theme {
        rgb(0x3b4252)
    } else {
        rgb(0xdedcd4)
    };
    let muted = if props.dark_theme {
        rgb(0x9ca3af)
    } else {
        rgb(0x6e7781)
    };

    let tab_cb = std::rc::Rc::new(on_select_tab);
    let mut tab_bar = div()
        .flex()
        .flex_wrap()
        .gap(px(4.0))
        .pb(px(8.0))
        .border_b_1()
        .border_color(border);
    for tab in DashboardTab::ALL {
        let is_active = tab == props.active_tab;
        let cb = tab_cb.clone();
        tab_bar = tab_bar.child(
            div()
                .id(gpui_kit::ElementId::Name(
                    format!("dash-tab-{:?}", tab).into(),
                ))
                .px(px(6.0))
                .py(px(3.0))
                .rounded(px(4.0))
                .text_xs()
                .bg(if is_active { rgb(0x3b82f6) } else { bg })
                .text_color(if is_active { rgb(0xffffff) } else { muted })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cb(tab, window, cx);
                })
                .child(tab.label()),
        );
    }

    let stats = compute_sheet_statistics(props.snapshot, StandardPageConfig::default());
    let parsed = parse_xl(props.snapshot);
    let src = props.snapshot.text_string();

    let mut body = div().flex().flex_col().gap(px(8.0)).pt(px(8.0)).text_xs();

    match props.active_tab {
        DashboardTab::Overview => {
            let kw_line = if props.keywords.is_empty() {
                "无关键词".to_string()
            } else {
                props.keywords.join(" · ")
            };
            body = body
                .child(format!("文稿 ID：{}", props.snapshot.id.0))
                .child(format!("版本：rev {}", props.snapshot.rev.0))
                .child(format!(
                    "属性：{}{}",
                    if props.snapshot.favorite {
                        "★收藏 "
                    } else {
                        ""
                    },
                    if props.snapshot.material {
                        "[素材]"
                    } else {
                        "正文张"
                    }
                ))
                .child(format!("关键词：{kw_line}"))
                .child(format!(
                    "词数：{} · 字符：{}",
                    stats.words, stats.chars_with_spaces
                ));
        }
        DashboardTab::Progress => {
            if !props.selection.is_collapsed() {
                let r = props.selection.ordered_usize();
                let sel_stats = compute_text_statistics(&src[r], StandardPageConfig::default());
                body = body.child(format!(
                    "选区：{} 词 / {} 字符",
                    sel_stats.words, sel_stats.chars_with_spaces
                ));
            }
            body = body
                .child(format!("字符（含空格）：{}", stats.chars_with_spaces))
                .child(format!("字符（不含空格）：{}", stats.chars_without_spaces))
                .child(format!("词数：{}", stats.words))
                .child(format!(
                    "句子：{} · 段落：{}",
                    stats.sentences, stats.paragraphs
                ))
                .child(format!("标准页（60×30）：{} 页", stats.standard_pages))
                .child(format!(
                    "阅读时长：常速 {}s / 朗读 {}s",
                    stats.reading_avg_secs, stats.reading_aloud_secs
                ));
        }
        DashboardTab::Outline => {
            if parsed.headings.is_empty() && props.snapshot.objects.is_empty() {
                body = body.child("当前文稿尚无标题或对象");
            } else {
                for h in &parsed.headings {
                    let indent = "  ".repeat(h.level.saturating_sub(1) as usize);
                    body = body.child(format!("{indent}H{} {}", h.level, h.title));
                }
                for obj in &props.snapshot.objects {
                    body = body.child(format!("{} [{}]", obj.display_badge(), obj.id.0));
                }
            }
        }
        DashboardTab::Attachments => {
            body = body
                .child(format!("内联对象数：{}", props.snapshot.objects.len()))
                .child("便笺附件永不进入成稿正文（X33）");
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
                        body = body.child(format!("#{count} {}", &src[span.content_range.clone()]));
                    }
                }
            }
            for obj in &props.snapshot.objects {
                if let ObjectKind::Footnote { body: sub } = &obj.kind {
                    count += 1;
                    body = body.child(format!("#{count} [脚注] {}", sub.source));
                }
            }
            if count == 0 {
                body = body.child("当前文稿无批注、评论或脚注");
            }
        }
        DashboardTab::Suggestions => {
            body = body.child("本地离线校对模式（未联网，正文不会自动上传）");
            let applicable: Vec<_> = props
                .suggestions
                .iter()
                .filter(|s| s.is_applicable(props.snapshot))
                .collect();
            if applicable.is_empty() {
                body = body.child("当前版本无待处理建议");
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
        .w(px(288.0))
        .h_full()
        .bg(bg)
        .border_l_1()
        .border_color(border)
        .p(px(12.0))
        .flex()
        .flex_col()
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .pb(px(6.0))
                .child("仪表板 · DASHBOARD"),
        )
        .child(tab_bar)
        .child(body)
}
