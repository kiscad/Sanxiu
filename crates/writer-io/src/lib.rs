//! M03-M06 format I/O: ExportPlan resolution (glued chains, material filtering, TOC),
//! Plain Text / Markdown / HTML / RTF export (E01/E02), TextBundle & Native Exchange (I03/I06),
//! and External Folders (I07).

pub mod exchange;
pub mod external_folder;
pub mod html_rtf;
pub mod publish;
pub mod styles;

use writer_core::{
    BlockKind, ExportExclusion, ExportPlan, GroupId, InlineSpanKind, ObjectKind, SheetId,
    SheetSnapshot, parse_xl,
};

/// Scope intent when generating an `ExportPlan` (Section 10.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportScope {
    /// Explicit single sheet (allows exporting a Material sheet).
    SingleSheet,
    /// Multi-sheet selection, Group, or Project (excludes Material sheets).
    Collection,
}

/// Output visibility mode: Final excludes deletions/comments; Revision retains them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportMode {
    Final,
    Revision,
}

/// Build an `ExportPlan` applying Section 10.1 ordering, glued-chain inclusion, and Material exclusion.
pub fn build_export_plan(
    selected_ids: &[SheetId],
    all_sheets: &[SheetSnapshot],
    glued_chains: &[Vec<SheetId>],
    scope: ExportScope,
    format: impl Into<String>,
    style: impl Into<String>,
) -> ExportPlan {
    let mut expanded: Vec<SheetId> = Vec::new();
    for id in selected_ids {
        // If this sheet belongs to a glued chain, expand the whole chain in order.
        if let Some(chain) = glued_chains.iter().find(|c| c.contains(id)) {
            for member in chain {
                if !expanded.contains(member) {
                    expanded.push(member.clone());
                }
            }
        } else if !expanded.contains(id) {
            expanded.push(id.clone());
        }
    }

    let mut included_ids = Vec::new();
    let mut excluded = Vec::new();
    let mut revisions = Vec::new();

    for id in expanded {
        let Some(sheet) = all_sheets.iter().find(|s| s.id == id) else {
            excluded.push(ExportExclusion {
                id,
                reason: "missing".into(),
            });
            continue;
        };
        if scope == ExportScope::Collection && sheet.material {
            excluded.push(ExportExclusion {
                id,
                reason: "material".into(),
            });
            continue;
        }
        revisions.push((sheet.id.clone(), sheet.rev));
        included_ids.push(sheet.id.clone());
    }

    ExportPlan {
        format: format.into(),
        style: style.into(),
        included_ids,
        excluded,
        revisions,
    }
}

/// Neutral intermediate representation produced from an `ExportPlan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportIr {
    pub plan: ExportPlan,
    pub toc_titles: Vec<String>,
    pub footnotes: Vec<(usize, String)>,
    pub plain_text: String,
    pub markdown: String,
}

/// Render an `ExportPlan` into `ExportIr` (E01: Plain Text + Markdown with footnote numbering & TOC).
pub fn render_export_ir(plan: ExportPlan, sheets: &[SheetSnapshot], mode: ExportMode) -> ExportIr {
    let mut toc_titles = Vec::new();
    let mut footnotes: Vec<(usize, String)> = Vec::new();
    let mut plain_parts = Vec::new();
    let mut md_parts = Vec::new();
    let mut seen_toc = false;

    for id in &plan.included_ids {
        let Some(sheet) = sheets.iter().find(|s| &s.id == id) else {
            continue;
        };
        let src = sheet.text_string();
        let parsed = parse_xl(sheet);

        let mut sheet_plain_lines = Vec::new();
        let mut sheet_md_lines = Vec::new();

        // Helper to render nested inline XL inside formatted spans (e.g. `**正文++内部意见++**` B09).
        let render_inline_slice = |slice: &str,
                                   slice_base: usize,
                                   sheet: &SheetSnapshot,
                                   mode: ExportMode,
                                   footnotes: &mut Vec<(usize, String)>|
         -> (String, String) {
            let nested = writer_core::parse_xl_str(slice, &sheet.objects);
            let mut p_out = String::new();
            let mut m_out = String::new();
            if let Some(blk) = nested.blocks.first() {
                let mut cur = 0usize;
                for sp in &blk.spans {
                    if sp.full_range.start < cur {
                        continue;
                    }
                    if sp.full_range.start > cur {
                        let seg = &slice[cur..sp.full_range.start];
                        p_out.push_str(seg);
                        m_out.push_str(seg);
                    }
                    let sub = &slice[sp.content_range.clone()];
                    let abs_start = slice_base + sp.full_range.start;
                    match &sp.kind {
                        InlineSpanKind::InlineComment => {
                            if mode == ExportMode::Revision {
                                p_out.push_str(sub);
                                m_out.push_str("<!-- ");
                                m_out.push_str(sub);
                                m_out.push_str(" -->");
                            }
                        }
                        InlineSpanKind::Deletion => {
                            if mode == ExportMode::Revision {
                                p_out.push_str(sub);
                                m_out.push_str("~~");
                                m_out.push_str(sub);
                                m_out.push_str("~~");
                            }
                        }
                        InlineSpanKind::Bold => {
                            p_out.push_str(sub);
                            m_out.push_str("**");
                            m_out.push_str(sub);
                            m_out.push_str("**");
                        }
                        InlineSpanKind::Emphasis => {
                            p_out.push_str(sub);
                            m_out.push('*');
                            m_out.push_str(sub);
                            m_out.push('*');
                        }
                        InlineSpanKind::FootnoteRef { .. } => {
                            if let Some(obj) = sheet.objects.iter().find(|o| {
                                o.start.0 == abs_start
                                    && matches!(o.kind, ObjectKind::Footnote { .. })
                            }) && let ObjectKind::Footnote { body } = &obj.kind
                            {
                                let num = footnotes.len() + 1;
                                footnotes.push((num, body.source.clone()));
                                p_out.push_str(&format!("[{num}]"));
                                m_out.push_str(&format!("[^{num}]"));
                            } else {
                                // B09: literal `(fn)` with no attached Footnote object is preserved verbatim
                                p_out.push_str(&slice[sp.full_range.clone()]);
                                m_out.push_str(&slice[sp.full_range.clone()]);
                            }
                        }
                        InlineSpanKind::TableRef => {
                            if let Some(obj) = sheet.objects.iter().find(|o| {
                                o.start.0 == abs_start && matches!(o.kind, ObjectKind::Table { .. })
                            }) && let ObjectKind::Table { rows, .. } = &obj.kind
                            {
                                for row in rows {
                                    let cells: Vec<&str> = row
                                        .iter()
                                        .map(|c| {
                                            if c.is_placeholder {
                                                ""
                                            } else {
                                                c.text.as_str()
                                            }
                                        })
                                        .collect();
                                    if cells.iter().any(|c| !c.is_empty()) {
                                        let line_str = format!("| {} |\n", cells.join(" | "));
                                        p_out.push_str(&line_str);
                                        m_out.push_str(&line_str);
                                    }
                                }
                            } else {
                                // B09: literal `(tbl)` with no attached Table object is preserved verbatim
                                p_out.push_str(&slice[sp.full_range.clone()]);
                                m_out.push_str(&slice[sp.full_range.clone()]);
                            }
                        }
                        _ => {
                            p_out.push_str(sub);
                            m_out.push_str(sub);
                        }
                    }
                    cur = sp.full_range.end;
                }
                if cur < slice.len() {
                    let tail = &slice[cur..];
                    p_out.push_str(tail);
                    m_out.push_str(tail);
                }
            } else {
                p_out.push_str(slice);
                m_out.push_str(slice);
            }
            (p_out, m_out)
        };

        for block in &parsed.blocks {
            let line = &src[block.source_range.clone()];
            if line.trim() == "(toc)" {
                seen_toc = true;
                continue;
            }
            if block.kind == BlockKind::LineComment && mode == ExportMode::Final {
                continue;
            }
            if let BlockKind::Heading { level, title_range } = &block.kind {
                let title = src[title_range.clone()].trim().to_string();
                if seen_toc && *level <= 2 && !title.is_empty() {
                    toc_titles.push(title.clone());
                }
            }

            let mut plain_line = String::new();
            let mut md_line = String::new();
            let mut cursor = block.source_range.start;

            // Strip heading prefix for plain text; keep for Markdown.
            if let BlockKind::Heading { level, title_range } = &block.kind {
                let hashes = "#".repeat(*level as usize);
                md_line.push_str(&hashes);
                md_line.push(' ');
                cursor = title_range.start;
            }

            for span in &block.spans {
                if span.full_range.start < cursor {
                    continue;
                }
                if span.full_range.start > cursor {
                    let seg = &src[cursor..span.full_range.start];
                    plain_line.push_str(seg);
                    md_line.push_str(seg);
                }
                let inner = &src[span.content_range.clone()];
                match &span.kind {
                    InlineSpanKind::Bold => {
                        let (ip, im) = render_inline_slice(
                            inner,
                            span.content_range.start,
                            sheet,
                            mode,
                            &mut footnotes,
                        );
                        plain_line.push_str(&ip);
                        md_line.push_str("**");
                        md_line.push_str(&im);
                        md_line.push_str("**");
                    }
                    InlineSpanKind::Emphasis => {
                        let (ip, im) = render_inline_slice(
                            inner,
                            span.content_range.start,
                            sheet,
                            mode,
                            &mut footnotes,
                        );
                        plain_line.push_str(&ip);
                        md_line.push('*');
                        md_line.push_str(&im);
                        md_line.push('*');
                    }
                    InlineSpanKind::Highlight => {
                        let (ip, im) = render_inline_slice(
                            inner,
                            span.content_range.start,
                            sheet,
                            mode,
                            &mut footnotes,
                        );
                        plain_line.push_str(&ip);
                        md_line.push_str(&im);
                    }
                    InlineSpanKind::Deletion => {
                        if mode == ExportMode::Revision {
                            let (ip, im) = render_inline_slice(
                                inner,
                                span.content_range.start,
                                sheet,
                                mode,
                                &mut footnotes,
                            );
                            plain_line.push_str(&ip);
                            md_line.push_str("~~");
                            md_line.push_str(&im);
                            md_line.push_str("~~");
                        }
                    }
                    InlineSpanKind::InlineComment => {
                        if mode == ExportMode::Revision {
                            plain_line.push_str(inner);
                            md_line.push_str("<!-- ");
                            md_line.push_str(inner);
                            md_line.push_str(" -->");
                        }
                    }
                    InlineSpanKind::InlineCode => {
                        plain_line.push_str(inner);
                        md_line.push('`');
                        md_line.push_str(inner);
                        md_line.push('`');
                    }
                    InlineSpanKind::Link { .. } => {
                        let (ip, im) = render_inline_slice(
                            inner,
                            span.content_range.start,
                            sheet,
                            mode,
                            &mut footnotes,
                        );
                        plain_line.push_str(&ip);
                        md_line.push('[');
                        md_line.push_str(&im);
                        md_line.push(']');
                    }
                    InlineSpanKind::Annotation => {
                        // X33: Annotated body text is always retained in final output.
                        let (ip, im) = render_inline_slice(
                            inner,
                            span.content_range.start,
                            sheet,
                            mode,
                            &mut footnotes,
                        );
                        plain_line.push_str(&ip);
                        md_line.push_str(&im);
                    }
                    InlineSpanKind::EquationInline => {
                        plain_line.push_str(inner);
                        md_line.push_str("$$");
                        md_line.push_str(inner);
                        md_line.push_str("$$");
                    }
                    InlineSpanKind::RawSourceInline => {
                        plain_line.push_str(inner);
                        md_line.push_str(inner);
                    }
                    InlineSpanKind::TableRef => {
                        // X20: Placeholder table cells are excluded from export.
                        // B09: Literal `(tbl)` without an attached Table object is preserved verbatim.
                        if let Some(obj) = sheet.objects.iter().find(|o| {
                            o.start.0 == span.full_range.start
                                && matches!(o.kind, ObjectKind::Table { .. })
                        }) && let ObjectKind::Table { rows, .. } = &obj.kind
                        {
                            for row in rows {
                                let cells: Vec<&str> = row
                                    .iter()
                                    .map(|c| {
                                        if c.is_placeholder {
                                            ""
                                        } else {
                                            c.text.as_str()
                                        }
                                    })
                                    .collect();
                                if cells.iter().any(|c| !c.is_empty()) {
                                    let line_str = format!("| {} |\n", cells.join(" | "));
                                    plain_line.push_str(&line_str);
                                    md_line.push_str(&line_str);
                                }
                            }
                        } else {
                            let literal = &src[span.full_range.clone()];
                            plain_line.push_str(literal);
                            md_line.push_str(literal);
                        }
                    }
                    InlineSpanKind::FootnoteRef { object_id } => {
                        // B09: Literal `(fn)` without an attached Footnote object is preserved verbatim.
                        if let Some(oid) = object_id
                            && let Some(obj) = sheet.object_by_id(oid)
                            && let ObjectKind::Footnote { body } = &obj.kind
                        {
                            let num = footnotes.len() + 1;
                            footnotes.push((num, body.source.clone()));
                            plain_line.push_str(&format!("[{num}]"));
                            md_line.push_str(&format!("[^{num}]"));
                        } else {
                            let literal = &src[span.full_range.clone()];
                            plain_line.push_str(literal);
                            md_line.push_str(literal);
                        }
                    }
                }
                cursor = span.full_range.end;
            }

            if cursor < block.source_range.end {
                let tail = &src[cursor..block.source_range.end];
                plain_line.push_str(tail);
                md_line.push_str(tail);
            }

            sheet_plain_lines.push(plain_line);
            sheet_md_lines.push(md_line);
        }

        plain_parts.push(sheet_plain_lines.join("\n"));
        md_parts.push(sheet_md_lines.join("\n"));
    }

    let mut plain_text = plain_parts.join("\n\n");
    let mut markdown = md_parts.join("\n\n");

    if !footnotes.is_empty() {
        plain_text.push_str("\n\n");
        markdown.push_str("\n\n");
        for (num, body) in &footnotes {
            plain_text.push_str(&format!("[{num}] {body}\n"));
            markdown.push_str(&format!("[^{num}]: {body}\n"));
        }
    }

    ExportIr {
        plan,
        toc_titles,
        footnotes,
        plain_text,
        markdown,
    }
}

/// I02: Import a plain-text or Markdown string into a new `SheetSnapshot`, normalizing CRLF to LF.
pub fn import_text_as_sheet(group_id: GroupId, raw: &str) -> SheetSnapshot {
    let normalized = raw.replace("\r\n", "\n");
    SheetSnapshot::new(SheetId::generate(), group_id, &normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_core::{ByteOffset, InlineObject, ObjectId, SubDocument};

    #[test]
    fn t08_export_plan_glued_material_and_toc() {
        let mut a = SheetSnapshot::new(
            SheetId("A".into()),
            GroupId("G".into()),
            "# 卷首\n(toc)\n## 潮汐\n潮起++内部意见++(fn)",
        );
        let fn_pos = a.text_string().find("(fn)").unwrap();
        a.objects.push(InlineObject {
            id: ObjectId("fn-a".into()),
            start: ByteOffset(fn_pos),
            end: ByteOffset(fn_pos + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("海图"),
            },
        });
        let b = SheetSnapshot::new(
            SheetId("B".into()),
            GroupId("G".into()),
            "## 归航\n### 尾声\n潮落",
        );
        let mut m = SheetSnapshot::new(
            SheetId("M".into()),
            GroupId("G".into()),
            "SENTINEL_MATERIAL_M",
        );
        m.material = true;

        let all = vec![a, b, m];
        let glued = vec![vec![SheetId("A".into()), SheetId("B".into())]];

        // 1. Selecting A expands glued chain A + B
        let plan_a = build_export_plan(
            &[SheetId("A".into())],
            &all,
            &glued,
            ExportScope::SingleSheet,
            "markdown",
            "final",
        );
        assert_eq!(
            plan_a.included_ids,
            vec![SheetId("A".into()), SheetId("B".into())]
        );

        // 2. Selecting group G (A, B, M) excludes Material M
        let plan_g = build_export_plan(
            &[
                SheetId("A".into()),
                SheetId("B".into()),
                SheetId("M".into()),
            ],
            &all,
            &glued,
            ExportScope::Collection,
            "markdown",
            "final",
        );
        assert_eq!(
            plan_g.included_ids,
            vec![SheetId("A".into()), SheetId("B".into())]
        );
        assert_eq!(plan_g.excluded.len(), 1);
        assert_eq!(plan_g.excluded[0].id, SheetId("M".into()));
        assert_eq!(plan_g.excluded[0].reason, "material");

        let ir = render_export_ir(plan_g, &all, ExportMode::Final);
        assert_eq!(ir.toc_titles, vec!["潮汐", "归航"]);
        assert!(!ir.markdown.contains("内部意见"));
        assert!(ir.markdown.contains("[^1]: 海图"));

        // 3. Explicit single-sheet export of Material M succeeds
        let plan_m = build_export_plan(
            &[SheetId("M".into())],
            &all,
            &glued,
            ExportScope::SingleSheet,
            "plain",
            "final",
        );
        assert_eq!(plan_m.included_ids, vec![SheetId("M".into())]);
    }

    /// P0 Regression B09 (`review_final.rs` probe):
    /// Final Markdown must strip inline comments nested inside bold/emphasis AND preserve
    /// literal `(fn)` / `(tbl)` strings when no attached object exists.
    #[test]
    fn p0_b09_final_strips_nested_comments_and_keeps_literal_markers() {
        let s = SheetSnapshot::new(
            SheetId("b09".into()),
            GroupId("g".into()),
            "**正文++内部意见++**\nA(fn)B\nA(tbl)B",
        );
        let plan = build_export_plan(
            std::slice::from_ref(&s.id),
            std::slice::from_ref(&s),
            &[],
            ExportScope::SingleSheet,
            "markdown",
            "final",
        );
        let md = render_export_ir(plan, &[s], ExportMode::Final).markdown;
        assert!(
            !md.contains("内部意见")
                && md.contains("**正文**")
                && md.contains("A(fn)B")
                && md.contains("A(tbl)B"),
            "unexpected final markdown: {md:?}"
        );
    }
}
