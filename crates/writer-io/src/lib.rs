//! M03-M06 format I/O: ExportPlan resolution (glued chains, material filtering, TOC),
//! Plain Text / Markdown / HTML / RTF export (E01/E02), TextBundle & Native Exchange (I03/I06),
//! and External Folders (I07).

pub mod exchange;
pub mod external_folder;
pub mod html_rtf;
pub mod publish;
pub mod styles;

pub mod document;
mod docx;
mod math;

use document::Block;
use std::collections::{HashMap, HashSet};
use writer_core::{ExportExclusion, ExportPlan, GroupId, SheetId, SheetSnapshot};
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
    let chains: HashMap<_, _> = glued_chains
        .iter()
        .enumerate()
        .flat_map(|(i, chain)| chain.iter().map(move |id| (id, i)))
        .collect();
    let lookup: HashMap<_, _> = all_sheets.iter().map(|s| (&s.id, s)).collect();
    let mut expanded = Vec::new();
    let mut seen = HashSet::new();
    let mut visited = HashSet::new();
    for id in selected_ids {
        if let Some(index) = chains.get(id) {
            if !visited.insert(*index) {
                continue;
            }
            for member in &glued_chains[*index] {
                if seen.insert(member) {
                    expanded.push(member.clone());
                }
            }
        } else if seen.insert(id) {
            expanded.push(id.clone());
        }
    }

    let mut included_ids = Vec::new();
    let mut excluded = Vec::new();
    let mut revisions = Vec::new();

    for id in expanded {
        let Some(sheet) = lookup.get(&id) else {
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
    pub warnings: Vec<String>,
    // Backend renderers consume these nodes, never a second interpretation
    // of the user text as Markdown, Typst markup or HTML.
    blocks: Vec<Block>,
    notes: Vec<Vec<Block>>,
}

/// Freeze export policy, object numbering and revisions once for all formats.
pub fn render_export_ir(plan: ExportPlan, sheets: &[SheetSnapshot], mode: ExportMode) -> ExportIr {
    document::build(plan, sheets, mode)
}

/// I02: Import a plain-text or Markdown string into a new `SheetSnapshot`, normalizing CRLF to LF.
pub fn import_text_as_sheet(group_id: GroupId, raw: &str) -> SheetSnapshot {
    let normalized = raw.replace("\r\n", "\n");
    SheetSnapshot::new(SheetId::generate(), group_id, &normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_core::{ByteOffset, InlineObject, ObjectId, ObjectKind, SubDocument};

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
