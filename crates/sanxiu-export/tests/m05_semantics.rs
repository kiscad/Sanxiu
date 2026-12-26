use sanxiu_core::{
    ByteOffset, GroupId, InlineObject, InlineSpanKind, ObjectId, ObjectKind, SheetId,
    SheetSnapshot, TableCell, parse_xl,
};
use sanxiu_export::{ExportMode, ExportScope, build_export_plan, render_export_ir};

/// T12: Verify extended Markdown XL objects (annotation {text}, equation $$...$$,
/// raw inline ~...~, raw block ~~, table (tbl) with placeholder exclusion, and code isolation).
#[test]
fn t12_extended_xl_objects_table_placeholders_and_annotations() {
    let src = "# 语义测试\n{受批注文字} $$E=mc^2$$ ~<b>raw</b>~ (tbl)\n~~原始块\n`{非批注}`";
    let tbl_pos = src.find("(tbl)").unwrap();
    let mut snap = SheetSnapshot::new(SheetId("t12".into()), GroupId("g1".into()), src);

    // Default 3x4 table with placeholders; only row 0 col 0 is real user input
    let mut tbl = InlineObject::default_table(
        ObjectId("tbl-1".into()),
        ByteOffset(tbl_pos),
        ByteOffset(tbl_pos + 5),
    );
    if let ObjectKind::Table { rows, .. } = &mut tbl.kind {
        rows[0][0] = TableCell::value("真实数据");
    }
    snap.objects.push(tbl);

    let parsed = parse_xl(&snap);
    let line1_spans = &parsed.blocks[1].spans;
    assert!(
        line1_spans
            .iter()
            .any(|s| s.kind == InlineSpanKind::Annotation)
    );
    assert!(
        line1_spans
            .iter()
            .any(|s| s.kind == InlineSpanKind::EquationInline)
    );
    assert!(
        line1_spans
            .iter()
            .any(|s| s.kind == InlineSpanKind::RawSourceInline)
    );
    assert!(
        line1_spans
            .iter()
            .any(|s| s.kind == InlineSpanKind::TableRef)
    );
    assert_eq!(
        parsed.blocks[2].kind,
        sanxiu_core::BlockKind::RawSourceBlock
    );

    // Code isolation: `{非批注}` on line 3 is InlineCode, NOT Annotation
    let line3_spans = &parsed.blocks[3].spans;
    assert_eq!(line3_spans.len(), 1);
    assert_eq!(line3_spans[0].kind, InlineSpanKind::InlineCode);

    // Export retains annotated body text & real table cell, excludes sample placeholder text ("示例1-2")
    let plan = build_export_plan(
        &[SheetId("t12".into())],
        std::slice::from_ref(&snap),
        &[],
        ExportScope::SingleSheet,
        "markdown",
        "final",
    );
    let ir = render_export_ir(plan, &[snap], ExportMode::Final);
    assert!(ir.markdown.contains("受批注文字"));
    assert!(ir.markdown.contains("$$E=mc^2$$"));
    assert!(ir.markdown.contains("真实数据"));
    assert!(!ir.markdown.contains("示例1-2"));
}
