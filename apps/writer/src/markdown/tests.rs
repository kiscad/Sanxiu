use super::*;
use std::os::unix::fs::symlink;

fn make(root: &Path) {
    fs::create_dir_all(root.join("专题/第二节")).unwrap();
    fs::write(
        root.join("专题/intro.md"),
        "# Welcome\n\n[下篇](第二节/next.md) [说明](../a%20b.txt)\n\n`[code](absent)`",
    )
    .unwrap();
    fs::write(root.join("专题/case.md"), "# welcome\n\n二").unwrap();
    fs::write(root.join("专题/same.md"), "# Welcome\n\n三").unwrap();
    fs::write(
        root.join("专题/第二节/next.md"),
        "# 下一篇\n\n[上篇](../intro.md)",
    )
    .unwrap();
    fs::write(root.join("a b.txt"), "payload").unwrap();
}

#[test]
fn roundtrip_and_duplicate_strategies() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("markdown");
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    let out = dir.path().join("out");
    make(&source);
    let plan = preview_import(&a, &source, false).unwrap();
    assert!(!a.exists());
    assert_eq!((plan.report.notes, plan.report.assets), (4, 1));
    assert!(!plan.report.failed(), "{:?}", plan.report.items);
    let store = WriterStore::open(&a).unwrap();
    plan.apply(Some(&store)).unwrap();
    let repeated = preview_import(&a, &source, false).unwrap();
    assert_eq!((repeated.report.notes, repeated.report.skipped), (0, 4));
    assert!(!repeated.can_apply());
    let plan = preview_export(&a, &out).unwrap();
    assert!(!out.exists());
    assert!(plan.can_apply(), "{:?}", plan.report.items);
    plan.apply(None).unwrap();
    assert!(preview_export(&a, &out).is_err());
    let mut names: Vec<_> = fs::read_dir(out.join("专题"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_lowercase())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["welcome (2).md", "welcome (3).md", "welcome.md", "第二节"]
    );
    let second = WriterStore::open(&b).unwrap();
    let plan = preview_import(&b, &out, false).unwrap();
    assert!(plan.can_apply(), "{:?}", plan.report.items);
    plan.apply(Some(&second)).unwrap();
    for vault in [&a, &b] {
        let repo = LibraryRepository::new(vault.join("library.sqlite"));
        let snapshot = repo.markdown_snapshot().unwrap();
        assert_eq!(snapshot.notes.len(), 4);
        assert_eq!(snapshot.groups.len(), 3);
        let child = snapshot.groups.iter().find(|g| g.name == "第二节").unwrap();
        let parent = snapshot.groups.iter().find(|g| g.name == "专题").unwrap();
        assert_eq!(child.parent.as_ref(), Some(&parent.id));
        let next = snapshot.notes.iter().find(|n| n.title == "下一篇").unwrap();
        let intro = snapshot
            .notes
            .iter()
            .find(|n| n.sheet.text_string().contains("下篇"))
            .unwrap();
        assert_eq!(intro.sheet.group_id, parent.id);
        assert_eq!(next.sheet.group_id, child.id);
        assert_eq!(
            repo.note_relations(&next.sheet.id).unwrap().incoming[0]
                .link
                .id,
            intro.sheet.id
        );
        assert_eq!(
            repo.note_relations(&intro.sheet.id).unwrap().incoming[0]
                .link
                .id,
            next.sheet.id
        );
        let hash = digest(b"payload");
        assert_eq!(snapshot.assets.len(), 1);
        assert_eq!(
            fs::read(
                vault
                    .join("assets")
                    .join(&hash[..12])
                    .join(&snapshot.assets[&hash])
            )
            .unwrap(),
            b"payload"
        );
        assert_eq!(
            intro.sheet.text_string(),
            format!(
                "# Welcome\n\n[下篇](writer-local://sheet/{}?created={}) [说明](asset://{hash}.txt)\n\n`[code](absent)`",
                next.sheet.id.0, next.created
            )
        );
    }
    let plan = preview_import(&a, &source, true).unwrap();
    plan.apply(Some(&store)).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    assert_eq!(repo.markdown_snapshot().unwrap().notes.len(), 8);
}

#[test]
fn resource_rewrites_ignore_code_and_preserve_extensions_across_roundtrips() {
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("source");
    fs::create_dir(&src).unwrap();
    let png = include_bytes!("../../assets/sanxiu-128.png");
    fs::write(src.join("first.png"), png).unwrap();
    fs::write(src.join("second.bin"), png).unwrap();
    fs::write(src.join("example.txt"), "must not import").unwrap();
    let code = "~~~markdown\n[x](example.txt)\n~~~\n\n    [y](missing.txt)\n\n";
    let images = "![img](<first.png> \"caption\")\n\n[file](second.bin)";
    fs::write(src.join("sample.md"), format!("# 样例\n\n{code}{images}")).unwrap();
    fs::write(
        src.join("shared.md"),
        "# 共用\n\n[file](second.bin) ![](first.png)",
    )
    .unwrap();
    let hash = digest(png);
    let first = temp.path().join("first");
    let out = temp.path().join("out");
    let second = temp.path().join("second");
    for (source, vault) in [(&src, &first), (&out, &second)] {
        let plan = preview_import(vault, source, false).unwrap();
        assert!(plan.can_apply(), "{:?}", plan.report.items);
        assert_eq!(plan.report.assets, 2);
        let store = WriterStore::open_exclusive(vault).unwrap();
        plan.apply(Some(&store)).unwrap();
        let snapshot = LibraryRepository::new(store.db_path())
            .markdown_snapshot()
            .unwrap();
        assert_eq!(snapshot.assets.len(), 1);
        assert!(snapshot.assets[&hash].ends_with(".png"));
        assert_eq!(snapshot.notes.len(), 2);
        let sheets: Vec<_> = snapshot.notes.into_iter().map(|n| n.sheet).collect();
        let bodies: Vec<_> = sheets.iter().map(SheetSnapshot::text_string).collect();
        assert!(bodies.contains(&format!(
            "# 共用\n\n[file](asset://{hash}.bin) ![](asset://{hash}.png)"
        )));
        let text = bodies.iter().find(|s| s.starts_with("# 样例")).unwrap();
        assert_eq!(
            *text,
            format!(
                "# 样例\n\n{code}![img](<asset://{hash}.png> \"caption\")\n\n[file](asset://{hash}.bin)"
            )
        );
        if vault == &first {
            let plan = preview_export(vault, &out).unwrap();
            assert_eq!(plan.report.assets, 2);
            plan.apply(None).unwrap();
            for suffix in ["png", "bin"] {
                assert_eq!(
                    fs::read(out.join(format!("assets/{hash}.{suffix}"))).unwrap(),
                    png
                );
            }
            let copy = crate::recovery::save(temp.path(), &sheets, store.assets()).unwrap();
            let recovered = temp.path().join("recovered");
            crate::recovery::restore(&copy, &recovered).unwrap();
            let restored = WriterStore::open_exclusive(&recovered).unwrap();
            let inventory = restored.asset_inventory(true).unwrap();
            assert_eq!(inventory.len(), 1);
            assert_eq!(inventory[0].name, "first.png");
            assert_eq!(inventory[0].mime, "image/png");
            assert_eq!(inventory[0].locations.len(), 2);
            let from_recovery = temp.path().join("from-recovery");
            preview_export(&recovered, &from_recovery)
                .unwrap()
                .apply(None)
                .unwrap();
            for suffix in ["png", "bin"] {
                assert_eq!(
                    fs::read(from_recovery.join(format!("assets/{hash}.{suffix}"))).unwrap(),
                    png
                );
            }
        }
    }
}

#[test]
fn unresolved_current_attachment_blocks_markdown_publication() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let store = WriterStore::open_exclusive(&vault).unwrap();
    let hash = digest(b"not present");
    let sheet = SheetSnapshot::new(
        SheetId("unbound".into()),
        GroupId("inbox".into()),
        &format!("![missing](asset://{hash}.png)"),
    );
    store.create_sheet(sheet, 1).unwrap();
    let target = temp.path().join("unpublished");
    let plan = preview_export(&vault, &target).unwrap();
    assert!(plan.report.failed());
    assert!(
        plan.report.items[0]
            .details
            .iter()
            .any(|d| d.contains(&hash))
    );
    assert!(plan.apply(None).is_err());
    assert!(!target.exists());
    // A second sheet can own those bytes without satisfying this one.
    let owner = SheetId("other".into());
    store
        .create_sheet(
            SheetSnapshot::new(owner.clone(), GroupId("inbox".into()), "Other"),
            2,
        )
        .unwrap();
    let path = temp.path().join("other.bin");
    fs::write(&path, b"not present").unwrap();
    let actual = store
        .import_asset_for_sheet(&owner, path, "application/octet-stream", "attachment", 3)
        .unwrap();
    assert_eq!(actual.0, hash);
    assert!(preview_export(&vault, &target).unwrap().report.failed());
}

#[test]
fn standalone_attachments_are_exported_only_for_live_bindings() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let store = WriterStore::open_exclusive(&vault).unwrap();
    let repo = LibraryRepository::new(store.db_path());
    let attach = |note: &str, payload: &str, role: &str| {
        let id = SheetId(note.into());
        store
            .create_sheet(
                SheetSnapshot::new(id.clone(), GroupId("inbox".into()), note),
                1,
            )
            .unwrap();
        let path = temp.path().join("payload.txt");
        fs::write(&path, payload).unwrap();
        store
            .import_asset_for_sheet(&id, path, "text/plain", role, 2)
            .unwrap();
        id
    };
    attach("live", "shared", "attachment");
    attach("also live", "shared", "attachment");
    attach("no current attachment", "history only", "history");
    let removed = attach("removed", "trashed", "attachment");
    repo.trash_sheet(&removed, 3).unwrap();
    let out = temp.path().join("out");
    let plan = preview_export(&vault, &out).unwrap();
    assert_eq!(plan.report.assets, 1);
    assert_eq!(plan.report.notes, 3);
    assert_eq!(
        plan.report
            .items
            .iter()
            .filter(|i| i.status == Status::Transformed)
            .count(),
        2
    );
    plan.apply(None).unwrap();
    let hash = digest(b"shared");
    assert_eq!(
        fs::read(out.join(format!("assets/{hash}.txt"))).unwrap(),
        b"shared"
    );
    let target = temp.path().join("restored");
    let restored = WriterStore::open_exclusive(&target).unwrap();
    preview_import(&target, &out, false)
        .unwrap()
        .apply(Some(&restored))
        .unwrap();
    let snapshot = LibraryRepository::new(restored.db_path())
        .markdown_snapshot()
        .unwrap();
    for note in snapshot.notes {
        let count = usize::from(note.title.contains("live"));
        assert_eq!(note.attachments.len(), count);
        assert_eq!(note.sheet.text_string().matches(&hash).count(), count);
    }
    fs::remove_file(store.assets().path_for(&hash)).unwrap();
    let plan = preview_export(&vault, &temp.path().join("missing")).unwrap();
    assert!(plan.report.failed() && !plan.can_apply());
}

#[test]
fn invalid_paths_bad_encoding_attachment_swap_and_competing_publish_are_safe() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("markdown");
    let vault = dir.path().join("a");
    make(&source);
    let store = WriterStore::open(&vault).unwrap();
    let plan = preview_import(&vault, &source, false).unwrap();
    fs::write(source.join("a b.txt"), "changed").unwrap();
    assert!(plan.apply(Some(&store)).is_err());
    let repo = LibraryRepository::new(store.db_path());
    assert!(repo.markdown_snapshot().unwrap().notes.is_empty());
    fs::write(dir.path().join("secret"), "private").unwrap();
    symlink("../secret", source.join("link")).unwrap();
    fs::write(source.join("bad.md"), "[secret](../secret) [alias](link)").unwrap();
    fs::write(source.join("invalid.md"), [0xff]).unwrap();
    let plan = preview_import(&vault, &source, false).unwrap();
    assert_eq!(
        plan.report
            .items
            .iter()
            .filter(|i| i.status == Status::Failed)
            .count(),
        2
    );
    assert!(plan.apply(Some(&store)).is_err());
    let target = dir.path().join("new");
    let plan = preview_export(&vault, &target).unwrap();
    fs::create_dir(&target).unwrap();
    assert!(plan.apply(None).is_err());
    assert_eq!(fs::read_dir(target).unwrap().count(), 0);
}

#[gpui_kit::test]
fn menu_preview_cancel_confirm_skip_copy_and_export(cx: &mut gpui_kit::TestAppContext) {
    let (ws, v, _root) = crate::tests::interaction::setup(cx);
    let temp = tempfile::tempdir().unwrap();
    let from = temp.path().join("notes");
    let to = temp.path().join("portable");
    make(&from);
    let click = |v: &mut gpui_kit::VisualTestContext, name: &'static str| {
        let bounds = v.debug_bounds(name).expect(name);
        v.simulate_click(bounds.center(), Default::default());
        v.run_until_parked();
    };
    let open = |v: &mut gpui_kit::VisualTestContext| {
        v.simulate_keystrokes("f10 up up up up up up up up up enter");
        v.run_until_parked();
    };
    let choose = |v: &mut gpui_kit::VisualTestContext| {
        click(v, "md-import");
        v.simulate_path_prompt_response(|opts| {
            assert!(opts.directories && !opts.files && !opts.multiple);
            Some(vec![from.clone()])
        });
        v.run_until_parked();
    };
    open(v);
    choose(v);
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    v.update(|_, app| {
        assert_eq!(
            ws.read(app).repo.list_all_sheet_summaries().unwrap().len(),
            3
        )
    });
    open(v);
    choose(v);
    click(v, "md-apply");
    v.update(|_, app| {
        assert_eq!(
            ws.read(app).repo.list_all_sheet_summaries().unwrap().len(),
            7
        )
    });
    choose(v);
    assert!(v.debug_bounds("md-apply").is_none());
    click(v, "md-copies");
    click(v, "md-apply");
    v.update(|_, app| {
        assert_eq!(
            ws.read(app).repo.list_all_sheet_summaries().unwrap().len(),
            11
        )
    });
    click(v, "md-export");
    v.simulate_new_path_selection(|_| Some(to.clone()));
    v.run_until_parked();
    assert!(!to.exists());
    click(v, "md-apply");
    assert!(to.join(SIDECAR).is_file());
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    v.update(|_, app| assert_eq!(ws.read(app).overlay, OverlayMode::None));
}
