//! Offline layout and rasterization. No window, editor or vault state on the worker.
use crate::theme::WriterTheme;
use gpui_kit::RenderImage;
use mermaid_rs_renderer::{
    DiagramKind, Direction, Graph, Layout, LayoutConfig, NodeShape, Theme, compute_layout,
    layout::{DiagramData, flowchart_quality_metrics},
    parse_mermaid_strict, render_svg,
};
use resvg::{tiny_skia, usvg};
use std::sync::{Arc, LazyLock};

#[derive(Clone)]
pub(in crate::editor_element) struct Diagram {
    pub image: Arc<RenderImage>,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::editor_element) enum Failure {
    Invalid,
    TooLarge,
}

pub(super) const MAX_BYTES: usize = 64 * 1024;
pub(super) const MAX_LINES: usize = 512;

fn palette(dark: bool, high: bool) -> Theme {
    let surface = WriterTheme::for_mode(dark).with_contrast(high);
    let hex = |color: gpui_kit::Hsla| format!("#{:06x}", u32::from(color.to_rgb()) >> 8);
    let fg = hex(surface.fg_heading);
    let paper = hex(surface.bg_editor);
    let node = if dark { "#203d39" } else { "#e9f5f0" };
    let border = if high {
        hex(surface.accent)
    } else if dark {
        "#6ba995".into()
    } else {
        "#659c8c".into()
    };
    let line = hex(surface.fg_secondary);
    Theme {
        font_family: "Noto Sans CJK SC, Noto Sans, Liberation Sans, DejaVu Sans, sans-serif".into(),
        font_size: 14.,
        primary_color: node.into(),
        primary_text_color: fg.clone(),
        primary_border_color: border.clone(),
        background: paper.clone(),
        edge_label_background: paper,
        line_color: line.clone(),
        cluster_background: hex(surface.bg_toolbar),
        cluster_border: hex(surface.border_popover),
        sequence_actor_fill: node.into(),
        sequence_actor_border: border,
        sequence_actor_line: line,
        sequence_note_fill: hex(surface.bg_code),
        sequence_note_border: hex(surface.warning),
        text_color: fg,
        ..if dark { Theme::dark() } else { Theme::modern() }
    }
}

fn compact_layout(graph: &Graph, theme: &Theme) -> (Layout, LayoutConfig) {
    // Each end cap of a cylinder takes at least 6 px. Reserve enough
    // space to keep its lower arc clear of the label's baseline.
    let cylinders = graph.nodes.values().any(|n| n.shape == NodeShape::Cylinder);
    let mut config = LayoutConfig {
        node_spacing: 25.,
        rank_spacing: 23.,
        node_padding_x: 12.,
        node_padding_y: if cylinders { 12. } else { 6. },
        label_line_height: 1.25,
        ..Default::default()
    };
    let mut natural = compute_layout(graph, theme, &config);
    if graph.kind != DiagramKind::Flowchart {
        return (natural, config);
    }
    if matches!(graph.direction, Direction::TopDown | Direction::BottomTop) {
        wrap_vertical_chain(&mut natural, graph.direction);
        return (natural, config);
    }
    // Try the engine's serpentine layout only for long horizontal flows.
    // A global aspect target would stretch even short flows and class diagrams.
    if natural.width > 680. && natural.width > 3. * natural.height {
        config.preferred_aspect_ratio = Some(1.65);
        let folded = compute_layout(graph, theme, &config);
        config.preferred_aspect_ratio = None;
        if folded.width < natural.width * 0.85
            && folded.height < natural.width * 0.65
            && let (Some(new), Some(old)) = (
                flowchart_quality_metrics(&folded),
                flowchart_quality_metrics(&natural),
            )
            && new.hard_violation_count() <= old.hard_violation_count()
            && new.crossings <= old.crossings
        {
            return (folded, config);
        }
    }
    (natural, config)
}

// The engine only wraps horizontal ranks. For a tall, strictly linear
// sequence, alternate down/up columns, with one short arrow at each turn.
// Keep the original routing for branches, loops, subgraphs and edge labels.
fn wrap_vertical_chain(layout: &mut Layout, direction: Direction) {
    let count = layout.nodes.len();
    if layout.height < 700.
        || layout.height < 3. * layout.width
        || count < 6
        || layout.edges.len() + 1 != count
        || !layout.subgraphs.is_empty()
        || layout.nodes.values().any(|n| {
            n.hidden
                || !matches!(
                    n.shape,
                    NodeShape::Rectangle | NodeShape::RoundRect | NodeShape::Stadium
                )
        })
        || layout
            .edges
            .iter()
            .any(|e| e.label.is_some() || e.start_label.is_some() || e.end_label.is_some())
    {
        return;
    }
    let mut nodes = layout.nodes.values_mut().collect::<Vec<_>>();
    nodes.sort_by(|a, b| a.y.total_cmp(&b.y));
    let upward = direction == Direction::BottomTop;
    if upward {
        nodes.reverse();
    }
    if !nodes.windows(2).all(|pair| {
        layout
            .edges
            .iter()
            .any(|e| e.from == pair[0].id && e.to == pair[1].id)
    }) {
        return;
    }
    let dx = nodes.iter().map(|n| n.width).fold(0., f32::max) + 32.;
    let dy = nodes.iter().map(|n| n.height).fold(0., f32::max) + 24.;
    // Maximize the readable scale in a typical writing pane, with a margin
    // before changing layout. Very wide labels can make wrapping worse.
    let mut best = 0.8 * layout.height / 510.;
    let mut rows = count;
    for columns in 2..=6 {
        let lines = count.div_ceil(columns);
        let cost = (columns as f32 * dx / 650.).max(lines as f32 * dy / 510.);
        if cost < best {
            best = cost;
            rows = lines;
        }
    }
    if rows == count {
        return;
    }
    for (i, n) in nodes.into_iter().enumerate() {
        let col = i / rows;
        let row = if (col % 2 == 1) ^ upward {
            rows - 1 - i % rows
        } else {
            i % rows
        };
        n.x = (col as f32 + 0.5) * dx - n.width / 2. - 8.;
        n.y = (row as f32 + 0.5) * dy - n.height / 2. - 4.;
    }
    layout.width = count.div_ceil(rows) as f32 * dx - 16.;
    layout.height = rows as f32 * dy - 8.;
    for edge in &mut layout.edges {
        let a = &layout.nodes[&edge.from];
        let b = &layout.nodes[&edge.to];
        let x = a.x + a.width / 2.;
        let y = a.y + a.height / 2.;
        edge.points = if (x - b.x - b.width / 2.).abs() > 1. {
            vec![(a.x + a.width, y), (b.x, y)]
        } else if a.y < b.y {
            vec![(x, a.y + a.height), (x, b.y)]
        } else {
            vec![(x, a.y), (x, b.y + b.height)]
        };
    }
}

// The renderer sometimes centers short class multiplicities on the arrow
// itself, or places a decision label underneath its source diamond.
fn separate_labels(layout: &mut Layout) {
    for edge in &mut layout.edges {
        let (Some(&(x, y)), Some(&(tx, ty))) = (edge.points.first(), edge.points.last()) else {
            continue;
        };
        if layout.kind == DiagramKind::Class && (tx - x).abs() < 1. && (ty - y).abs() > 38. {
            for (label, anchor, end, dy) in [
                (
                    &edge.start_label,
                    &mut edge.start_label_anchor,
                    y,
                    (ty - y).signum(),
                ),
                (
                    &edge.end_label,
                    &mut edge.end_label_anchor,
                    ty,
                    (y - ty).signum(),
                ),
            ] {
                if let Some(label) = label
                    && anchor.is_some_and(|(ax, _)| (ax - x).abs() < label.width * 0.5 + 4.)
                {
                    *anchor = Some((x + label.width * 0.5 + 8., end + dy * 14.));
                }
            }
        }
        if layout.kind == DiagramKind::Flowchart
            && let (Some(label), Some((lx, ly))) = (&edge.label, edge.label_anchor)
            && let Some(from) = layout.nodes.get(&edge.from)
            && from.shape == NodeShape::Diamond
            && (tx - x).abs() < 8.
            && (ty - y).abs() >= label.height + 6.
            && (ly - (from.y + from.height / 2.)).abs() < (from.height + label.height) / 2.
            && (lx - (from.x + from.width / 2.)).abs() < (from.width + label.width) / 2.
        {
            let center = (x + tx) / 2.;
            let offset = label.width / 2. + 6.;
            let dx = if center > label.width + 8. {
                -offset
            } else {
                offset
            };
            if (center + dx + label.width / 2.) < layout.width {
                edge.label_anchor = Some((center + dx, (y + ty) / 2.));
            }
        }
    }
}

fn svg(source: &str, dark: bool, high: bool) -> Result<String, Failure> {
    use Failure::*;
    if source.len() > MAX_BYTES
        || source.lines().count() > MAX_LINES
        || source.matches('&').count() > 128
        || source.lines().any(|s| s.len() > 4096)
    {
        return Err(TooLarge);
    }
    let graph = parse_mermaid_strict(source).map_err(|_| Invalid)?.graph;
    if graph.nodes.len() > 160
        || graph.edges.len() > 320
        || graph.subgraphs.len() > 48
        || graph
            .block
            .as_ref()
            .is_some_and(|b| b.columns.unwrap_or(1) > 160)
    {
        return Err(TooLarge);
    }
    let theme = palette(dark, high);
    let (mut layout, config) = compact_layout(&graph, &theme);
    if matches!(layout.diagram, DiagramData::Error(_))
        || (matches!(layout.diagram, DiagramData::Graph { .. }) && layout.nodes.is_empty())
    {
        return Err(Invalid);
    }
    // Tint decisions and data stores without overriding explicit classDef/style colors.
    if graph.kind == DiagramKind::Flowchart {
        for node in layout.nodes.values_mut() {
            if node.style.fill.is_some() || node.style.stroke.is_some() {
                continue;
            }
            let (fill, stroke) = match (node.shape, dark) {
                (NodeShape::Diamond, false) => ("#fff2d9", "#bb8542"),
                (NodeShape::Diamond, true) => ("#433525", "#ddad70"),
                (NodeShape::Cylinder, false) => ("#edf0fb", "#7a88ba"),
                (NodeShape::Cylinder, true) => ("#2d344a", "#9ba9de"),
                _ => continue,
            };
            node.style.fill = Some(fill.into());
            node.style.stroke = Some(stroke.into());
        }
    }
    separate_labels(&mut layout);
    Ok(render_svg(&layout, &theme, &config))
}

fn rasterize(svg: &str) -> Result<Diagram, Failure> {
    use Failure::*;
    static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        Arc::new(fonts)
    });
    let options = usvg::Options {
        fontdb: FONTS.clone(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &options).map_err(|_| Invalid)?;
    let (width, height) = (tree.size().width(), tree.size().height());
    // Separate logical bounds from the texture. Resizing a pane does not
    // redo layout or allocate a new image on every mouse move.
    let scale = 2.0_f32
        .min(3072. / width.max(height))
        .min((2_000_000. / (width * height)).sqrt());
    let w = (width * scale).ceil() as u32;
    let h = (height * scale).ceil() as u32;
    let mut bitmap = tiny_skia::Pixmap::new(w, h).ok_or(TooLarge)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(w as f32 / width, h as f32 / height),
        &mut bitmap.as_mut(),
    );
    for pixel in bitmap.data_mut().as_chunks_mut::<4>().0 {
        gpui_kit::swap_rgba_pa_to_bgra(pixel);
    }
    let pixels = image::RgbaImage::from_raw(w, h, bitmap.take()).ok_or(Invalid)?;
    Ok(Diagram {
        width,
        height,
        image: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
    })
}

pub(super) fn draw(source: &str, dark: bool, high: bool) -> Result<Diagram, Failure> {
    // A malformed paste must not unwind through the editor's render loop.
    std::panic::catch_unwind(|| rasterize(&svg(source, dark, high)?))
        .unwrap_or(Err(Failure::Invalid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_syntax_produces_nonempty_offline_images() {
        for source in [
            "graph TD; A[开始]-->B{继续？}; B-->|是|A; B-->|否|C[结束]",
            "classDiagram\n  Animal <|-- Duck\n  Animal : +int age\n  Duck : +swim()",
            "sequenceDiagram\n participant U as 用户\n participant D as 文库\n U->>D: 保存\n D-->>U: 成功",
            "stateDiagram-v2\n [*] --> Draft\n Draft --> Done",
            "erDiagram\n AUTHOR ||--o{ BOOK : writes",
            "mindmap\n  root((工作))\n    意图\n    行动",
            "pie\n  \"A\" : 60\n  \"B\" : 40",
            "gantt\n  dateFormat YYYY-MM-DD\n  Design :a, 2025-01-01, 3d",
        ] {
            let rendered = draw(source, false, false).unwrap_or_else(|e| panic!("{source}: {e:?}"));
            let pixels = rendered.image.as_bytes(0).unwrap();
            assert!(pixels.len() <= 8_100_000);
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|p| p[3] > 200 && p[1] < 190)
                    .count()
                    > 80,
                "{source}"
            );
        }
    }

    #[test]
    fn long_chain_wraps_without_changing_labels_or_connectivity() {
        let source = "flowchart LR\nA[确定需求] --> B[设计架构] --> C[验证交互] --> D[编写代码] --> E[单元测试] --> F[手动验收] --> G[更新文档] --> H[发布到生产] --> I[回访用户] --> J[优化产品]";
        let graph = parse_mermaid_strict(source).unwrap().graph;
        let (layout, _) = compact_layout(&graph, &palette(false, false));
        assert_eq!(layout.nodes.len(), 10);
        assert_eq!(layout.edges.len(), 9);
        for (id, node) in &graph.nodes {
            assert_eq!(layout.nodes[id].label.lines.concat(), node.label);
        }
        for edge in &graph.edges {
            assert!(
                layout
                    .edges
                    .iter()
                    .any(|e| e.from == edge.from && e.to == edge.to)
            );
        }
        assert!(
            layout.width < 630. && layout.height < 480.,
            "{} × {}",
            layout.width,
            layout.height
        );
        assert_eq!(
            flowchart_quality_metrics(&layout)
                .unwrap()
                .hard_violation_count(),
            0
        );
    }

    #[test]
    fn straight_vertical_flows_wrap_but_a_return_edge_preserves_the_original_route() {
        let theme = palette(false, false);
        for direction in ["TD", "BT"] {
            let nodes = (1..=18)
                .map(|i| format!("N{i}[任务 {i}]"))
                .collect::<Vec<_>>();
            let source = format!("flowchart {direction}\n{}", nodes.join(" --> "));
            let graph = parse_mermaid_strict(&source).unwrap().graph;
            let (layout, config) = compact_layout(&graph, &theme);
            assert!(layout.width < 650. && layout.height < 510.);
            assert_eq!(layout.edges.len(), 17);
            assert_eq!(
                layout.nodes["N1"].y < layout.nodes["N2"].y,
                direction == "TD"
            );
            assert!(layout.edges.iter().all(|e| e.points.len() == 2));
            assert_eq!(
                flowchart_quality_metrics(&layout)
                    .unwrap()
                    .hard_violation_count(),
                0
            );
            let cyclic = parse_mermaid_strict(&format!("{source}\nN18 --> N1"))
                .unwrap()
                .graph;
            let original = compute_layout(&cyclic, &theme, &config);
            let (retained, _) = compact_layout(&cyclic, &theme);
            assert_eq!(retained.height, original.height);
        }
    }

    #[test]
    fn labels_and_theme_survive_both_palettes_and_user_overrides() {
        let source = "flowchart TD\nA[开始] --> B{复核}\nB -->|通过| C[(数据库)]";
        let light = svg(source, false, false).unwrap();
        let dark = svg(source, true, false).unwrap();
        for label in ["开始", "复核", "通过", "数据库"] {
            assert!(light.contains(label) && dark.contains(label));
        }
        assert!(light.contains("#fff2d9") && dark.contains("#433525"));
        let custom = svg(&format!("{source}\nstyle B fill:#abcdef"), false, false).unwrap();
        assert!(custom.contains("#abcdef") && !custom.contains("#fff2d9"));
    }

    #[test]
    fn invalid_and_oversized_inputs_keep_their_source() {
        for source in [
            "hello world",
            "flowchart TD\nA -->",
            "flowchart LR\nsubgraph A\nB-->C",
            "flowchart TD",
        ] {
            assert_eq!(svg(source, false, false), Err(Failure::Invalid), "{source}");
        }
        for source in [
            "a".repeat(MAX_BYTES + 1),
            "graph TD\nA-->B\n".repeat(MAX_LINES),
            "block-beta\ncolumns 1000000000\nA".to_string(),
            format!(
                "flowchart TD\n{}",
                (0..162).map(|i| format!("N{i}\n")).collect::<String>()
            ),
        ] {
            assert_eq!(svg(&source, false, false), Err(Failure::TooLarge));
        }
    }
}
