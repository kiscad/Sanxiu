//! Explicit attachment maintenance. Only the legacy verification path may
//! generate display files, always beside a private temporary copy.
use std::{
    ffi::{OsStr, OsString},
    path::Path,
};
use writer_store::{assets::AssetCleanup, schema::StoreError, writer_queue::WriterStore};

fn reproduce(copy: &Path) -> bool {
    writer_io::dotlottie::ensure_dotlottie_preview(copy).is_ok()
}

pub(crate) fn preview(store: &WriterStore) -> Result<AssetCleanup, StoreError> {
    store.preview_dotlottie_cleanup(reproduce)
}

pub(crate) fn apply(store: &WriterStore, plan: &AssetCleanup) -> Result<usize, StoreError> {
    store.apply_dotlottie_cleanup(plan, reproduce)
}

pub(crate) fn command(args: &[OsString]) -> i32 {
    run(args, false)
}

pub(crate) fn organize(args: &[OsString]) -> i32 {
    run(args, true)
}

fn run(args: &[OsString], organize: bool) -> i32 {
    let (vault, write) = match args {
        [path] if !organize => (path, false),
        [path, flag] if flag == "--apply" => (path, true),
        _ => {
            eprintln!(
                "Usage: writer clean-dotlottie VAULT [--apply] | writer organize-assets VAULT --apply"
            );
            return 2;
        }
    };
    if vault.is_empty() || vault.as_encoded_bytes().starts_with(b"-") {
        eprintln!("Invalid vault path · 无效文库路径");
        return 2;
    }
    let vault = Path::new(vault);
    match execute(vault, write, organize) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("Attachments · {error}");
            1
        }
    }
}

fn execute(vault: &Path, write: bool, organize: bool) -> Result<(), StoreError> {
    if !vault.symlink_metadata()?.is_dir()
        || !vault.join("FORMAT").symlink_metadata()?.is_file()
        || !vault.join("assets").symlink_metadata()?.is_dir()
    {
        return Err(StoreError::IntegrityFailed(
            "Invalid vault · 无效文库".into(),
        ));
    }
    let store = if write {
        if writer_store::profile::needs_confirmation(vault)
            && std::env::var_os("SANXIU_ALLOW_SHARED_VAULT").as_deref() != Some(OsStr::new("1"))
        {
            return Err(StoreError::IntegrityFailed(
                "Review vault permissions first · 请先确认文库目录权限".into(),
            ));
        }
        Some(WriterStore::open_exclusive(vault)?)
    } else {
        None
    };
    if let Some(store) = &store
        && organize
    {
        let count = store.organize_assets()?;
        println!("Organized · 已整理 {count}");
        return Ok(());
    }
    let plan = match &store {
        Some(store) => preview(store)?,
        None => WriterStore::preview_dotlottie_cleanup_at(vault, reproduce)?,
    };
    let bytes = plan.files.iter().map(|file| file.bytes).sum::<u64>();
    println!(
        "Verified previews · 已核验的旧预览文件 {} · {bytes} bytes",
        plan.files.len()
    );
    if let Some(store) = store {
        let count = apply(&store, &plan)?;
        println!("Removed · 已清理 {count}");
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_archive() -> Vec<u8> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    // A self-contained v2 ZIP with one 32-frame 32×24 vector scene.
    STANDARD
        .decode(concat!(
            "UEsDBBQAAAAAAJCLl11mf284SwAAAEsAAAANAAAAbWFuaWZlc3QuanNvbnsidmVyc2lvbiI6IjIiLCJh",
            "bmltYXRpb25zIjpbeyJpZCI6Im1haW4ifV0sImluaXRpYWwiOnsiYW5pbWF0aW9uIjoibWFpbiJ9fVBL",
            "AwQUAAAAAACQi5dd6Xp7Nj4AAAA+AAAACwAAAGEvbWFpbi5qc29ueyJ2IjoiNS43LjAiLCJmciI6MTAs",
            "ImlwIjowLCJvcCI6MzIsInciOjMyLCJoIjoyNCwibGF5ZXJzIjpbXX1QSwECFAMUAAAAAACQi5ddZn9v",
            "OEsAAABLAAAADQAAAAAAAAAAAAAAgAEAAAAAbWFuaWZlc3QuanNvblBLAQIUAxQAAAAAAJCLl13pens2",
            "PgAAAD4AAAALAAAAAAAAAAAAAACAAXYAAABhL21haW4uanNvblBLBQYAAAAAAgACAHQAAADdAAAAAAA=",
        ))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_legacy_cleanup_is_explicit_and_idempotent() {
        let bytes = test_archive();
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        let path = vault.as_os_str().to_owned();
        assert_eq!(command(std::slice::from_ref(&path)), 1);
        assert!(!vault.exists());
        let store = WriterStore::open(&vault).unwrap();
        let hash = store.assets().write_blob(&bytes).unwrap().0;
        let source = store.assets().path_for(&hash);
        assert!(reproduce(&source));
        assert_eq!(preview(&store).unwrap().files.len(), 27);
        assert_eq!(command(std::slice::from_ref(&path)), 0);
        let args = [path.clone(), "--apply".into()];
        assert_eq!(command(&args), 1); // An open editor owns the vault.
        assert_eq!(organize(std::slice::from_ref(&path)), 2);
        drop(store);
        assert_eq!(command(&[path, "--typo".into()]), 2);
        assert!(source.with_extension("preview.gif").is_file());
        assert_eq!(command(&args), 0);
        assert_eq!(command(&args), 0);
        assert_eq!(
            std::fs::read_dir(source.parent().unwrap()).unwrap().count(),
            1
        );
        assert_eq!(std::fs::read(source).unwrap(), bytes);
    }
}
