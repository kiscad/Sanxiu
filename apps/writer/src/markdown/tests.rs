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
            fs::read(vault.join("assets").join(&hash[..2]).join(&hash)).unwrap(),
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
