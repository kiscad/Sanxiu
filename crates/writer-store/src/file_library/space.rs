//! B04.13: Explainable space accounting, integrity check, and safe cleanup actions.
//! Separates active notes, trash, manifests, receipts, history, deduplicated
//! assets, capture data, disposable index, backups, sync cache, and temp files.
//! Never deletes files by extension.
use super::{
    Preview, Result, Snapshot, Writer,
    fast::FastView,
    index::{RebuildJob, index_path, remove_index},
};

const SHARED_ASSET_POOL: &str = ".sanxiu-b-asset-blobs";
const SHARED_CAPTURE_POOL: &str = ".sanxiu-b-capture-blobs";
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AreaUsage {
    pub files: u64,
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
}

impl AreaUsage {
    fn add_meta(&mut self, meta: &fs::Metadata) {
        self.files += 1;
        self.logical_bytes += meta.len();
        self.allocated_bytes += meta.blocks() * 512;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SpaceReport {
    pub integrity_ok: bool,
    pub integrity_error: Option<String>,
    pub notes: AreaUsage,
    pub trash: AreaUsage,
    pub manifests: AreaUsage,
    pub receipts: AreaUsage,
    pub history: AreaUsage,
    pub assets: AreaUsage,
    pub asset_unique_blobs: usize,
    pub asset_total_references: usize,
    pub asset_shared_savings_bytes: u64,
    pub capture: AreaUsage,
    pub index: AreaUsage,
    pub backups_protected: AreaUsage,
    pub backups_automatic: AreaUsage,
    pub backup_shared_pools: AreaUsage,
    pub sync_cache: AreaUsage,
    pub temp: AreaUsage,
    pub reclaimable_gc_files: usize,
    pub reclaimable_gc_bytes: u64,
    pub reclaimable_index_bytes: u64,
    pub protected_reasons: BTreeMap<String, Vec<String>>,
}

fn walk_area(dir: &Path, usage: &mut AreaUsage) -> Result<()> {
    if !dir.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            walk_area(&entry.path(), usage)?;
        } else if meta.is_file() {
            usage.add_meta(&meta);
        }
    }
    Ok(())
}

/// Produce an explainable, category-by-category space breakdown for a B library
/// (and optional sibling backup root), including integrity status and GC preview.
pub fn inspect_space(
    library_root: &Path,
    backup_root: Option<&Path>,
    writer: Option<&Writer>,
) -> Result<SpaceReport> {
    let mut report = SpaceReport {
        integrity_ok: true,
        integrity_error: None,
        notes: AreaUsage::default(),
        trash: AreaUsage::default(),
        manifests: AreaUsage::default(),
        receipts: AreaUsage::default(),
        history: AreaUsage::default(),
        assets: AreaUsage::default(),
        asset_unique_blobs: 0,
        asset_total_references: 0,
        asset_shared_savings_bytes: 0,
        capture: AreaUsage::default(),
        index: AreaUsage::default(),
        backups_protected: AreaUsage::default(),
        backups_automatic: AreaUsage::default(),
        backup_shared_pools: AreaUsage::default(),
        sync_cache: AreaUsage::default(),
        temp: AreaUsage::default(),
        reclaimable_gc_files: 0,
        reclaimable_gc_bytes: 0,
        reclaimable_index_bytes: 0,
        protected_reasons: BTreeMap::new(),
    };

    // Integrity check: full Snapshot verification detects external tampering or missing files.
    let snap = match Snapshot::open(library_root) {
        Ok(s) => Some(s),
        Err(e) => {
            report.integrity_ok = false;
            report.integrity_error = Some(e.to_string());
            None
        }
    };

    // Identify trashed note paths so active notes and trash are accounted separately.
    let mut trashed_paths = BTreeSet::new();
    if let Some(s) = &snap {
        for row in s.state().notes.values() {
            if row["deleted"] != 0
                && let Some(p) = row["file"]["path"].as_str()
            {
                trashed_paths.insert(p.to_owned());
            }
        }
        // Compute deduplicated asset reference savings.
        let mut sizes = BTreeMap::<String, u64>::new();
        if let Some(assets) = s.state().media["assets"].as_array() {
            for a in assets {
                if let (Some(h), Some(sz)) = (a["sha256"].as_str(), a["byte_len"].as_u64()) {
                    sizes.insert(h.to_owned(), sz);
                }
            }
        }
        report.asset_unique_blobs = sizes.len();
        let mut ref_counts = BTreeMap::<String, usize>::new();
        if let Some(refs) = s.state().media["asset_refs"].as_array() {
            for r in refs {
                if let Some(h) = r["sha256"].as_str() {
                    *ref_counts.entry(h.to_owned()).or_default() += 1;
                    report.asset_total_references += 1;
                }
            }
        }
        for (h, count) in ref_counts {
            if count > 1
                && let Some(&sz) = sizes.get(&h)
            {
                report.asset_shared_savings_bytes += sz * (count as u64 - 1);
            }
        }
    }

    // Walk library root categories.
    for entry in fs::read_dir(library_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let meta = entry.metadata()?;
        if meta.is_file() {
            if name_str.starts_with(".b03-") || name_str.starts_with(".sanxiu-") {
                report.temp.add_meta(&meta);
            } else {
                report.manifests.add_meta(&meta);
            }
            continue;
        }
        if !meta.is_dir() {
            continue;
        }
        let sub = entry.path();
        match name_str.as_ref() {
            "manifests" => walk_area(&sub, &mut report.manifests)?,
            "receipts" => walk_area(&sub, &mut report.receipts)?,
            "history" => walk_area(&sub, &mut report.history)?,
            "assets" => walk_area(&sub, &mut report.assets)?,
            "capture-v1" => walk_area(&sub, &mut report.capture)?,
            "local" => walk_area(&sub, &mut report.manifests)?,
            "cache" => {
                for ce in fs::read_dir(&sub)? {
                    let ce = ce?;
                    let cm = ce.metadata()?;
                    let cname = ce.file_name();
                    let cs = cname.to_string_lossy();
                    if cm.is_file() {
                        if cs.starts_with(".rebuild-") {
                            report.temp.add_meta(&cm);
                        } else {
                            report.index.add_meta(&cm);
                        }
                    }
                }
            }
            "notes" => {
                // Separate trashed current manuscripts from active/retired notes.
                for b in fs::read_dir(&sub)? {
                    let b = b?;
                    if !b.file_type()?.is_dir() {
                        continue;
                    }
                    let bname = b.file_name().to_string_lossy().into_owned();
                    for nf in fs::read_dir(b.path())? {
                        let nf = nf?;
                        let nm = nf.metadata()?;
                        if !nm.is_file() {
                            continue;
                        }
                        let rel = format!("notes/{bname}/{}", nf.file_name().to_string_lossy());
                        if trashed_paths.contains(&rel) {
                            report.trash.add_meta(&nm);
                        } else {
                            report.notes.add_meta(&nm);
                        }
                    }
                }
            }
            ".retired" => walk_area(&sub, &mut report.temp)?,
            n if n.starts_with(".sanxiu-") || n.starts_with(".new-") => {
                walk_area(&sub, &mut report.temp)?
            }
            _ => {}
        }
    }

    report.reclaimable_index_bytes = report.index.logical_bytes;

    // Optional GC preview (only when integrity is OK and a writer handle is provided).
    if report.integrity_ok
        && let Some(w) = writer
        && let Ok(plan) = w.preview()
    {
        report.reclaimable_gc_files = plan.candidates.len();
        report.reclaimable_gc_bytes = plan.candidates.values().sum();
        report.protected_reasons = plan.protected;
    }

    // Optional backup root accounting.
    if let Some(broot) = backup_root
        && broot.try_exists()?
    {
        for entry in fs::read_dir(broot)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == SHARED_ASSET_POOL || name == SHARED_CAPTURE_POOL {
                walk_area(&entry.path(), &mut report.backup_shared_pools)?;
            } else if name.starts_with("bk-") {
                let meta_path = entry.path().join("BACKUP.json");
                let protected = fs::read(&meta_path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .is_some_and(|v| v["kind"] == "manual_protected");
                if protected {
                    walk_area(&entry.path(), &mut report.backups_protected)?;
                } else {
                    walk_area(&entry.path(), &mut report.backups_automatic)?;
                }
            } else if name.starts_with(".sanxiu-") {
                walk_area(&entry.path(), &mut report.temp)?;
            }
        }
    }

    Ok(report)
}

/// Safely rebuild only the disposable note index (`cache/index.sqlite`), never
/// touching originals, manifests, receipts, history, or capture data.
pub fn rebuild_index_only(library_root: &Path) -> Result<()> {
    remove_index(library_root)?;
    let view = FastView::open(library_root)?;
    let job = RebuildJob::start(&view, None, &[])?;
    let _ = job.finish(&view)?;
    debug_assert!(index_path(library_root).is_file());
    Ok(())
}

/// Execute a verified, non-extension-based garbage collection pass using a
/// previously inspected `Preview`.
pub fn collect_verified(writer: &Writer, plan: &Preview, include_assets: bool) -> Result<()> {
    writer.collect(plan, include_assets)
}
