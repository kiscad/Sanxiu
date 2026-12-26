use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use sanxiu_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot, SubDocument,
};
use sanxiu_export::{
    ExportMode, ExportScope, build_export_plan,
    exchange::{export_native_exchange_bundle, import_native_exchange_bundle},
    external_folder::{ExternalFolderError, ExternalFolderMount, ExternalSyncEvent},
    html_rtf::{render_html, render_rtf},
    render_export_ir,
};

/// T14: Native I06 Exchange Bundle lossless roundtrip (Unicode, order, objects, asset SHA-256),
/// and E02 HTML/RTF export with explicit RTF table degradation warning.
#[test]
fn t14_native_exchange_and_html_rtf_export() {
    let dir = TempDir::new().unwrap();

    // 1. Native I06 lossless exchange bundle roundtrip
    let mut s1 = SheetSnapshot::new(
        SheetId("s-1".into()),
        GroupId("g-1".into()),
        "# 卷首\n雨(fn)停\n(tbl)",
    );
    let fn_pos = s1.text_string().find("(fn)").unwrap();
    let tbl_pos = s1.text_string().find("(tbl)").unwrap();
    s1.objects.push(InlineObject {
        id: ObjectId("fn-1".into()),
        start: ByteOffset(fn_pos),
        end: ByteOffset(fn_pos + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("海图"),
        },
    });
    s1.objects.push(InlineObject::default_table(
        ObjectId("tbl-1".into()),
        ByteOffset(tbl_pos),
        ByteOffset(tbl_pos + 5),
    ));

    let blob = b"immutable-binary-asset".to_vec();
    let mut h = Sha256::new();
    h.update(&blob);
    let sha = format!("{:x}", h.finalize());
    let mut asset_map = HashMap::new();
    asset_map.insert(sha.clone(), blob.clone());

    let ex_dir = dir.path().join("native-bundle");
    export_native_exchange_bundle(&ex_dir, "lib-uuid-1", std::slice::from_ref(&s1), &asset_map)
        .unwrap();

    let (manifest, imported_sheets, imported_assets) =
        import_native_exchange_bundle(&ex_dir).unwrap();
    assert_eq!(manifest.sheet_order, vec!["s-1"]);
    assert_eq!(imported_sheets.len(), 1);
    assert_eq!(imported_sheets[0].text_string(), s1.text_string());
    assert_eq!(imported_sheets[0].objects, s1.objects);
    assert_eq!(imported_assets.get(&sha).unwrap(), &blob);

    // 3. E02 HTML + RTF export with explicit RTF table degradation warning
    let plan = build_export_plan(
        &[SheetId("s-1".into())],
        std::slice::from_ref(&s1),
        &[],
        ExportScope::SingleSheet,
        "html",
        "final",
    );
    let ir = render_export_ir(plan, std::slice::from_ref(&s1), ExportMode::Final);
    let html = render_html(&ir, true, "卷首");
    assert!(html.content.contains("<h1>卷首</h1>"));
    assert!(html.content.contains("<!DOCTYPE html>"));

    let rtf = render_rtf(&ir, &[s1]);
    assert!(rtf.content.starts_with("{\\rtf1"));
    assert_eq!(rtf.warnings.len(), 1);
    assert!(rtf.warnings[0].contains("RTF table fidelity"));
}

/// T15: External Folders clean reload and unmounted directory safety.
#[test]
fn t15_external_folder_sync_and_unmount_safety() {
    let dir = TempDir::new().unwrap();
    let file_path = dir.path().join("chapter1.md");
    fs::write(&file_path, "# Chapter 1\nOriginal text").unwrap();

    let mut mount = ExternalFolderMount::open(dir.path(), "md").unwrap();
    let rel = Path::new("chapter1.md");
    assert_eq!(
        mount.get(rel).unwrap().content,
        "# Chapter 1\nOriginal text"
    );

    // 1. External editor modifies disk while buffer is clean -> reloads seamlessly
    fs::write(&file_path, "# Chapter 1\nExternal v2").unwrap();
    assert_eq!(
        mount.poll_external_change(rel).unwrap(),
        ExternalSyncEvent::ReloadedClean("# Chapter 1\nExternal v2".into())
    );
    assert_eq!(
        mount.poll_external_change(rel).unwrap(),
        ExternalSyncEvent::Unchanged
    );

    // 2. Unmounted / missing root directory returns RootUnavailable instead of deleting tracked sheets
    fs::remove_dir_all(dir.path()).unwrap();
    assert!(matches!(
        mount.scan(),
        Err(ExternalFolderError::RootUnavailable(_))
    ));
    assert!(mount.get(rel).is_some());
}
