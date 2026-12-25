//! An isolated storage test. The desktop tests exercise the real renderer.
use std::{fs, os::unix::fs::symlink, path::Path};
use tempfile::TempDir;
use writer_core::{GroupId, SheetId, SheetSnapshot};
use writer_store::{
    schema::StoreError,
    writer_queue::{FaultInjector, WriterStore},
};

fn render(copy: &Path) -> bool {
    let hash = copy.file_name().unwrap().to_str().unwrap();
    assert_eq!(fs::read(copy).unwrap(), b"test archive");
    fs::write(
        copy.with_extension("preview.thorvg"),
        format!("thorvg-v2:{hash}\n24"),
    )
    .unwrap();
    fs::write(copy.with_extension("preview.gif"), b"gif").unwrap();
    fs::write(copy.with_extension("poster.png"), b"frame 0").unwrap();
    for n in 0..24 {
        fs::write(
            copy.with_extension(format!("frame-{n:05}.png")),
            format!("frame {n}"),
        )
        .unwrap();
    }
    true
}

fn fixture() -> (TempDir, WriterStore, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let store = WriterStore::open(temp.path().join("vault")).unwrap();
    let hash = store.assets().write_blob(b"test archive").unwrap().0;
    let source = store.assets().root().join(&hash[..2]).join(&hash);
    let pending = store
        .stage_editor_asset(b"test archive", "application/zip+dotlottie", "测试.lottie")
        .unwrap();
    let note = SheetSnapshot::new(
        SheetId::generate(),
        GroupId("inbox".into()),
        &format!("![demo](asset://{hash}.lottie)"),
    );
    store
        .create_sheet_with_assets(note, vec![pending], 10)
        .unwrap();
    render(&source);
    (temp, store, source)
}

#[test]
fn cleanup_is_distinct_from_orphan_gc_and_preserves_the_source() {
    let (temp, store, source) = fixture();
    let unrelated = source.with_extension("frame-00042.png");
    fs::write(&unrelated, b"personal").unwrap();
    assert_eq!(store.gc_orphan_assets().unwrap(), 0);
    let plan = store.preview_dotlottie_cleanup(render).unwrap();
    assert_eq!(
        plan,
        WriterStore::preview_dotlottie_cleanup_at(&temp.path().join("vault"), render).unwrap()
    );
    assert_eq!(plan.files.len(), 27);
    assert!(plan.metadata.is_empty());
    let lease = store.assets().acquire_lease("backup");
    assert!(store.apply_dotlottie_cleanup(&plan, render).is_err());
    drop(lease);
    store.set_faults(FaultInjector {
        force_read_only: true,
        ..Default::default()
    });
    assert!(matches!(
        store.apply_dotlottie_cleanup(&plan, render),
        Err(StoreError::ReadOnly)
    ));
    store.set_faults(Default::default());
    assert!(plan.files.iter().all(|item| item.path.is_file()));
    assert_eq!(store.apply_dotlottie_cleanup(&plan, render).unwrap(), 27);
    assert!(
        store
            .preview_dotlottie_cleanup(render)
            .unwrap()
            .files
            .is_empty()
    );
    assert_eq!(store.verify_integrity().unwrap(), 1);
    assert_eq!(fs::read(source).unwrap(), b"test archive");
    assert_eq!(fs::read(unrelated).unwrap(), b"personal");
}

#[test]
fn only_complete_unchanged_groups_are_eligible() {
    let (_temp, store, source) = fixture();
    let plan = store.preview_dotlottie_cleanup(render).unwrap();
    let gif = source.with_extension("preview.gif");
    let marker = source.with_extension("preview.thorvg");
    let poster = source.with_extension("poster.png");
    let frame = source.with_extension("frame-00000.png");
    let no_match = || {
        assert!(
            store
                .preview_dotlottie_cleanup(render)
                .unwrap()
                .files
                .is_empty()
        );
        assert!(store.apply_dotlottie_cleanup(&plan, render).is_err());
        assert!(marker.is_file());
    };
    fs::write(&gif, b"new").unwrap();
    no_match();
    fs::write(&gif, b"gif").unwrap();
    fs::remove_file(&poster).unwrap();
    no_match();
    symlink(&frame, &poster).unwrap();
    no_match();
    fs::remove_file(&poster).unwrap();
    fs::hard_link(&frame, &poster).unwrap();
    no_match();
    fs::remove_file(&poster).unwrap();
    fs::write(&poster, b"frame 0").unwrap();
    fs::write(&marker, b"unknown cache").unwrap();
    no_match();
    render(&source);
    fs::write(&source, b"wrong bytes").unwrap();
    no_match();
    assert_eq!(fs::read(&frame).unwrap(), b"frame 0");
}

#[test]
fn old_previews_can_be_cleaned_after_the_original_is_organized() {
    let (_temp, store, source) = fixture();
    let hash = source.file_name().unwrap().to_str().unwrap();
    assert_eq!(store.organize_assets().unwrap(), 1);
    assert!(!source.exists());
    let plan = store.preview_dotlottie_cleanup(render).unwrap();
    assert_eq!(store.apply_dotlottie_cleanup(&plan, render).unwrap(), 27);
    assert_eq!(store.verify_integrity().unwrap(), 1);
    assert_eq!(
        fs::read(store.assets().path_for(hash)).unwrap(),
        b"test archive"
    );
}
