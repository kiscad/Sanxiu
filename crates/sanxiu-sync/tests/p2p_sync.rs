//! Integration tests for Sanxiu's Tailscale LAN P2P sync engine (Phases S1–S4).
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use sanxiu_core::{
    ByteOffset, EditTransaction, FolderId, InlineObject, NoteId, NoteSnapshot, ObjectId,
    ObjectKind, Selection, SubDocument, TextEdit,
};
use sanxiu_store::library::{LibraryRepository, WorkspaceState};
use sanxiu_sync::{
    P2pServer, ServerEvent, SyncErrorKind, build_manifest, load_local_state,
    purge_legacy_demo_conflicts, save_local_state, save_user_config, sync_with_peer,
    sync_with_peer_cancellable, update_local_relay,
};
use sanxiu_store::preferences::{ThemeMode, WriterPreferences};
use sanxiu_store::writer_queue::WriterStore;

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

struct TestPeer {
    _dir: TempDir,
    store: Arc<WriterStore>,
    lock: Arc<Mutex<()>>,
    server: Option<P2pServer>,
    _events: Arc<Mutex<Vec<ServerEvent>>>,
}

impl TestPeer {
    fn new(name: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(WriterStore::open(dir.path()).unwrap());
        let mut st = load_local_state(store.vault_root()).unwrap();
        st.device_name = name.to_owned();
        st.device_id = format!("{}-dev", name.to_lowercase().replace(' ', "-"));
        save_local_state(store.vault_root(), &st).unwrap();
        let lock = Arc::new(Mutex::new(()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev_clone = Arc::clone(&events);
        let server = P2pServer::start(
            "127.0.0.1:0",
            Arc::clone(&store),
            Arc::clone(&lock),
            Arc::new(move |ev| {
                ev_clone.lock().unwrap().push(ev);
            }),
        )
        .unwrap();
        Self {
            _dir: dir,
            store,
            lock,
            server: Some(server),
            _events: events,
        }
    }

    fn addr(&self) -> String {
        self.server.as_ref().unwrap().local_addr().to_string()
    }

    fn go_offline(&mut self) {
        if let Some(mut s) = self.server.take() {
            s.stop();
        }
    }

    fn sync_to(&self, addr: &str) -> sanxiu_sync::ApplyResult {
        sync_with_peer(&self.store, addr, &self.lock).unwrap()
    }

    fn create_note(&self, text: &str) -> NoteId {
        let id = NoteId(uuid::Uuid::new_v4().to_string());
        let snap = NoteSnapshot::new(id.clone(), FolderId("inbox".into()), text);
        self.store.create_sheet(snap, now_unix_secs()).unwrap();
        id
    }

    fn append_text(&self, id: &NoteId, text: &str) {
        let sheet = self.store.load_sheet(id).unwrap();
        let end = sheet.len_bytes();
        let tx = EditTransaction::simple_text(
            &sheet,
            TextEdit::insert(ByteOffset(end), text),
            Selection::caret(ByteOffset(end)),
            Selection::caret(ByteOffset(end + text.len())),
            true,
            "edit",
        );
        self.store
            .commit_transaction(id.clone(), tx, now_unix_secs())
            .unwrap();
    }
}

fn dir_stats(root: &Path) -> (u64, usize) {
    let mut total_bytes = 0u64;
    let mut note_files = 0usize;
    fn walk(dir: &Path, total_bytes: &mut u64, note_files: &mut usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, total_bytes, note_files);
            } else if let Ok(m) = entry.metadata() {
                *total_bytes += m.len();
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".note.json"))
                {
                    *note_files += 1;
                }
            }
        }
    }
    walk(root, &mut total_bytes, &mut note_files);
    (total_bytes, note_files)
}

fn note_texts(peer: &TestPeer) -> BTreeMap<String, String> {
    let repo = LibraryRepository::read_only(peer.store.db_path());
    repo.list_all_sheet_summaries()
        .unwrap()
        .into_iter()
        .map(|summary| {
            let text = peer.store.load_sheet(&summary.id).unwrap().text_string();
            (summary.id.0, text)
        })
        .collect()
}

#[test]
fn two_peers_sync_all_six_domains_and_short_circuit() {
    let a = TestPeer::new("Ubuntu");
    let b = TestPeer::new("Omarchy");
    let now = now_unix_secs();

    // Domain 1: Note + text
    let sheet_id = a.create_note("# 散修第一篇\n\n测试正文。");
    a.append_text(&sheet_id, "\n追加段落。");

    // Domain 2: Group + Tag
    let grp_id = FolderId("proj-1".into());
    a.store
        .create_study_project(grp_id.clone(), "课题一", now)
        .unwrap();
    let repo_a = LibraryRepository::new(a.store.db_path());
    repo_a
        .add_keyword_to_sheet("notes", &sheet_id, "架构设计", "#3b82f6")
        .unwrap();

    // Domain 3: Asset + Named History Version
    let tmp_asset = tempfile::NamedTempFile::new().unwrap();
    let fake_png = b"\x89PNG\r\n\x1a\nfake-image-payload-for-p2p-test";
    std::fs::write(tmp_asset.path(), fake_png).unwrap();
    let asset_hash = a
        .store
        .import_asset_for_sheet(&sheet_id, tmp_asset.path(), "image/png", "attachment", now)
        .unwrap();
    a.store
        .create_version(&sheet_id, "初稿里程碑", now)
        .unwrap();

    // Domain 4: Web Capture (`capture-v1` logical records + blob)
    {
        let _cap_store = sanxiu_store::capture::CaptureStore::open(a.store.vault_root()).unwrap();
        let cap_dir = a.store.vault_root().join("capture-v1");
        let blob_bytes = b"captured-article-image-bytes";
        let blob_sha = format!(
            "{:x}",
            <sha2::Sha256 as sha2::Digest>::digest(blob_bytes)
        );
        let blob_dir = cap_dir.join("blobs").join(&blob_sha[..2]);
        std::fs::create_dir_all(&blob_dir).unwrap();
        std::fs::write(blob_dir.join(&blob_sha), blob_bytes).unwrap();

        let cap_db = rusqlite::Connection::open(cap_dir.join("catalog.sqlite")).unwrap();
        cap_db
            .execute(
                "INSERT INTO sources (id, identity, title, last_event, archived, trashed, state, reading, block, pos)
                 VALUES ('src-1', 'https://example.com/1', '剪藏文章标题', 1000, 0, 0, 'unread', NULL, 0, 0)",
                [],
            )
            .unwrap();
        cap_db
            .execute(
                "INSERT INTO revisions (seq, id, source, digest, title, author, published, platform, url, scope, preview, created, score, missing, saved, folded, payload)
                 VALUES (1, 'rev-1', 'src-1', 'dig-1', '剪藏文章标题', '作者', '2026-12-25', 'web', 'https://example.com/1', 'article', '摘要', 1000, 100, 0, 1, '剪藏正文内容', '{}')",
                [],
            )
            .unwrap();
        cap_db
            .execute(
                "INSERT INTO images (revision, slot, hash) VALUES ('rev-1', 0, ?1)",
                [&blob_sha],
            )
            .unwrap();
    }

    // Domain 5: Preferences (field-level LWW: A edits font_size_px, B edits theme independently!)
    let mut prefs_a = WriterPreferences::load_from_vault(a.store.vault_root());
    prefs_a.save_to_vault(a.store.vault_root()).unwrap();
    let _ = sanxiu_sync::build_manifest(&a.store).unwrap();
    prefs_a.font_size_px = 19.0;
    prefs_a.save_to_vault(a.store.vault_root()).unwrap();

    let mut prefs_b = WriterPreferences::load_from_vault(b.store.vault_root());
    prefs_b.save_to_vault(b.store.vault_root()).unwrap();
    let _ = sanxiu_sync::build_manifest(&b.store).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    prefs_b.theme = ThemeMode::Dark;
    prefs_b.save_to_vault(b.store.vault_root()).unwrap();

    // Domain 6: Relay / Workspace handoff state on A
    let ws_a = WorkspaceState {
        active_group_id: FolderId("inbox".into()),
        active_sheet_id: Some(sheet_id.clone()),
        caret_byte: 18,
        ..WorkspaceState::default()
    };
    repo_a.save_workspace_state(&ws_a).unwrap();
    update_local_relay(&a.store, &ws_a, None).unwrap();

    // Sync B -> A (bidirectional over real TCP!)
    let res = b.sync_to(&a.addr());
    assert!(!res.already_up_to_date);
    assert!(res.notes_changed.contains(&sheet_id.0));
    assert!(res.groups_changed);
    assert!(res.relations_changed);
    assert!(res.captures_changed);
    assert!(res.prefs_changed);
    let relay = res.relay_update.expect("B must receive A's handoff relay");
    assert_eq!(relay.device_name, "Ubuntu");
    assert_eq!(relay.workspace.active_sheet_id, Some(sheet_id.clone()));
    assert_eq!(relay.workspace.caret_byte, 18);

    // Verify all 6 domains landed intact on B!
    let b_sheet = b.store.load_sheet(&sheet_id).unwrap();
    assert_eq!(b_sheet.text_string(), "# 散修第一篇\n\n测试正文。\n追加段落。");

    let repo_b = LibraryRepository::read_only(b.store.db_path());
    let b_groups = repo_b.list_groups().unwrap();
    assert!(b_groups.iter().any(|g| g.id == grp_id && g.name == "课题一"));
    assert_eq!(
        repo_b.keywords_for_sheet(&sheet_id).unwrap(),
        vec!["架构设计".to_owned()]
    );

    // Verify asset bytes on B.
    let b_asset_path = b
        .store
        .vault_root()
        .join("assets")
        .join(&asset_hash.0[..2])
        .join(&asset_hash.0);
    assert_eq!(std::fs::read(&b_asset_path).unwrap(), fake_png);

    // Verify named history version on B.
    let b_versions = repo_b.list_versions(&sheet_id).unwrap();
    assert_eq!(b_versions.len(), 1);
    assert_eq!(b_versions[0].2, "初稿里程碑");

    // Verify capture-v1 logical records & blob on B.
    let cap_b = rusqlite::Connection::open(b.store.vault_root().join("capture-v1/catalog.sqlite"))
        .unwrap();
    let cap_title: String = cap_b
        .query_row("SELECT title FROM revisions WHERE id = 'rev-1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(cap_title, "剪藏文章标题");

    // Verify field-level LWW preferences on BOTH A and B:
    // B got A's font_size_px (19.0) AND kept its own Dark theme!
    let prefs_b_after = WriterPreferences::load_from_vault(b.store.vault_root());
    assert_eq!(prefs_b_after.font_size_px, 19.0);
    assert_eq!(prefs_b_after.theme, ThemeMode::Dark);

    // Wait briefly for server side (A) to finish applying B's theme, then verify A got Dark too!
    std::thread::sleep(Duration::from_millis(120));
    let prefs_a_after = WriterPreferences::load_from_vault(a.store.vault_root());
    assert_eq!(prefs_a_after.font_size_px, 19.0);
    assert_eq!(prefs_a_after.theme, ThemeMode::Dark);

    // Second sync MUST short-circuit via summary_digest in < 5ms!
    let res2 = b.sync_to(&a.addr());
    assert!(res2.already_up_to_date);
    assert_eq!(res2.blobs_received, 0);
    assert_eq!(res2.blobs_sent, 0);
}

#[test]
fn three_peers_relay_via_always_on_mac_mini() {
    let mut ubuntu = TestPeer::new("Ubuntu");
    let mac_mini = TestPeer::new("Mac mini");
    let omarchy = TestPeer::new("Omarchy");

    // Ubuntu writes a note and updates relay state.
    let id = ubuntu.create_note("# 夜间灵感\n\n通过 Mac mini 接力。");
    let ws = WorkspaceState {
        active_group_id: FolderId("inbox".into()),
        active_sheet_id: Some(id.clone()),
        caret_byte: 15,
        ..WorkspaceState::default()
    };
    LibraryRepository::new(ubuntu.store.db_path())
        .save_workspace_state(&ws)
        .unwrap();
    update_local_relay(&ubuntu.store, &ws, None).unwrap();

    // Ubuntu syncs to Mac mini, then Ubuntu goes completely offline!
    let r1 = ubuntu.sync_to(&mac_mini.addr());
    assert!(!r1.already_up_to_date);
    std::thread::sleep(Duration::from_millis(100));
    ubuntu.go_offline();

    // Next morning, Omarchy wakes up and syncs ONLY with Mac mini.
    let r2 = omarchy.sync_to(&mac_mini.addr());
    assert!(r2.notes_changed.contains(&id.0));
    assert_eq!(
        omarchy.store.load_sheet(&id).unwrap().text_string(),
        "# 夜间灵感\n\n通过 Mac mini 接力。"
    );
    let relay = r2.relay_update.expect("Omarchy receives Ubuntu's relay via Mac mini");
    assert_eq!(relay.device_name, "Ubuntu");
    assert_eq!(relay.workspace.active_sheet_id, Some(id));
    assert_eq!(relay.workspace.caret_byte, 15);
}

#[test]
fn offline_concurrent_edits_auto_merge_and_deterministic_conflict_copy() {
    let a = TestPeer::new("Ubuntu");
    let b = TestPeer::new("macOS");

    // Establish common base on Note 1 & Note 2.
    let n1 = a.create_note("Note 1 base");
    let n2 = a.create_note("Note 2 base");
    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(100));

    // Offline divergent edits:
    // - A edits Note 1 (fast-forward) and Note 2 (conflict)
    // - B edits Note 2 (conflict) and creates Note 3 (new)
    a.append_text(&n1, " + A fast-forward");
    a.append_text(&n2, " + A branch");
    std::thread::sleep(Duration::from_millis(10));
    b.append_text(&n2, " + B branch");
    let n3 = b.create_note("Note 3 from B");

    // Sync B <-> A!
    let res = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(150));

    // Note 1 fast-forwarded on B, Note 3 arrived on A, zero false conflicts on n1/n3.
    assert_eq!(
        b.store.load_sheet(&n1).unwrap().text_string(),
        "Note 1 base + A fast-forward"
    );
    assert_eq!(
        a.store.load_sheet(&n3).unwrap().text_string(),
        "Note 3 from B"
    );

    // Note 2 had a true concurrent edit -> deterministic conflict copy created on BOTH!
    assert_eq!(res.conflicts_created.len(), 1);
    let (orig_id, copy_id_str) = &res.conflicts_created[0];
    assert_eq!(orig_id, &n2.0);
    let copy_id = NoteId(copy_id_str.clone());

    let a_primary = a.store.load_sheet(&n2).unwrap().text_string();
    let b_primary = b.store.load_sheet(&n2).unwrap().text_string();
    assert_eq!(a_primary, b_primary, "both peers must agree on winner");

    let a_copy = a.store.load_sheet(&copy_id).unwrap().text_string();
    let b_copy = b.store.load_sheet(&copy_id).unwrap().text_string();
    assert_eq!(a_copy, b_copy, "both peers must create identical conflict copy");
    assert!(
        (a_primary.contains("B branch") && a_copy.contains("A branch"))
            || (a_primary.contains("A branch") && a_copy.contains("B branch")),
        "neither branch may lose a single character"
    );

    // Follow-up sync converges cleanly with zero new conflicts!
    let res2 = b.sync_to(&a.addr());
    assert!(res2.conflicts_created.is_empty());
    std::thread::sleep(Duration::from_millis(80));
    let res3 = b.sync_to(&a.addr());
    assert!(res3.already_up_to_date);
}

#[test]
fn three_peer_concurrent_edits_converge_to_fixed_conflict_copies() {
    let a = TestPeer::new("Ubuntu");
    let b = TestPeer::new("Mac mini");
    let c = TestPeer::new("Omarchy");

    let id = a.create_note("shared base");
    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(100));
    let _ = c.sync_to(&b.addr());
    std::thread::sleep(Duration::from_millis(100));

    a.append_text(&id, " + Ubuntu");
    std::thread::sleep(Duration::from_millis(5));
    b.append_text(&id, " + Mac mini");
    std::thread::sleep(Duration::from_millis(5));
    c.append_text(&id, " + Omarchy");

    // Introduce the three branches through different pairings, then repeatedly
    // interleave every direction. A copy already present on a peer must never
    // be forked again merely because it arrived through a third device.
    let first = b.sync_to(&a.addr());
    assert_eq!(first.conflicts_created.len(), 1);
    std::thread::sleep(Duration::from_millis(100));
    let second = c.sync_to(&b.addr());
    assert_eq!(second.conflicts_created.len(), 1);
    std::thread::sleep(Duration::from_millis(100));

    for round in 0..4 {
        let results = [
            a.sync_to(&c.addr()),
            b.sync_to(&a.addr()),
            c.sync_to(&b.addr()),
        ];
        assert!(
            results.iter().all(|r| r.conflicts_created.is_empty()),
            "round {round} created another conflict: {results:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = a.sync_to(&b.addr());
    let _ = b.sync_to(&c.addr());
    let _ = c.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(150));

    let a_notes = note_texts(&a);
    let b_notes = note_texts(&b);
    let c_notes = note_texts(&c);
    assert_eq!(a_notes, b_notes);
    assert_eq!(a_notes, c_notes);
    assert_eq!(a_notes.len(), 3, "primary plus exactly two losing branches");

    let prefix = format!("{}-conflict-", id.0);
    let copies: Vec<_> = a_notes
        .keys()
        .filter(|note_id| note_id.starts_with(&prefix))
        .collect();
    assert_eq!(copies.len(), 2, "unexpected note set: {a_notes:?}");
    for branch in [
        "shared base + Ubuntu",
        "shared base + Mac mini",
        "shared base + Omarchy",
    ] {
        assert_eq!(
            a_notes
                .values()
                .filter(|text| {
                    let body = if text.starts_with("<!-- 冲突副本 · 来自 ") {
                        text.split_once("-->\n")
                            .map(|(_, body)| body)
                            .unwrap_or(text.as_str())
                    } else {
                        text.as_str()
                    };
                    body == branch
                })
                .count(),
            1,
            "branch was lost or duplicated: {branch}; notes: {a_notes:?}"
        );
    }
    for copy_id in copies {
        assert!(
            a_notes[copy_id].starts_with("<!-- 冲突副本 · 来自 "),
            "copy lost its provenance banner: {copy_id}"
        );
    }

    let stable = a_notes.clone();
    for _ in 0..3 {
        let results = [
            c.sync_to(&a.addr()),
            a.sync_to(&b.addr()),
            b.sync_to(&c.addr()),
        ];
        assert!(results.iter().all(|r| r.conflicts_created.is_empty()));
        std::thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(note_texts(&a), stable);
    assert_eq!(note_texts(&b), stable);
    assert_eq!(note_texts(&c), stable);
}

#[test]
fn edit_wins_over_delete() {
    let a = TestPeer::new("Ubuntu");
    let b = TestPeer::new("Omarchy");

    let id = a.create_note("重要草稿");
    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(100));

    // A deletes & purges offline first.
    let repo_a = LibraryRepository::new(a.store.db_path());
    repo_a.trash_sheet(&id, now_unix_secs()).unwrap();
    a.store.purge_trashed_sheets(now_unix_secs() + 100).unwrap();
    // Observe A's purge so tombstone HLC is recorded BEFORE B's later edit.
    let _ = sanxiu_sync::build_manifest(&a.store).unwrap();

    std::thread::sleep(Duration::from_millis(15));

    // B edits the note offline LATER -> Edit MUST win over Delete!
    b.append_text(&id, "\n后来补充的重要内容");

    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(150));

    // Both A and B must preserve the edited note!
    assert_eq!(
        b.store.load_sheet(&id).unwrap().text_string(),
        "重要草稿\n后来补充的重要内容"
    );
    assert_eq!(
        a.store.load_sheet(&id).unwrap().text_string(),
        "重要草稿\n后来补充的重要内容"
    );
}

#[test]
fn disk_usage_stays_bounded_after_100_sync_rounds() {
    let a = TestPeer::new("Ubuntu");
    let b = TestPeer::new("Mac mini");

    let id = a.create_note("# 磁盘空间稳定性测试\n");
    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(80));

    for i in 0..50 {
        a.append_text(&id, &format!("A-{i} "));
        let _ = a.sync_to(&b.addr());
        b.append_text(&id, &format!("B-{i} "));
        let _ = b.sync_to(&a.addr());
    }
    std::thread::sleep(Duration::from_millis(100));

    let (a_bytes, a_notes) = dir_stats(a.store.vault_root());
    let (b_bytes, b_notes) = dir_stats(b.store.vault_root());
    let breakdown = |root: &Path| {
        let mut s = String::new();
        if let Ok(rd) = std::fs::read_dir(root) {
            for e in rd.flatten() {
                let p = e.path();
                let sz = if p.is_dir() { dir_stats(&p).0 } else { e.metadata().map(|m| m.len()).unwrap_or(0) };
                s.push_str(&format!("{}={}B ", e.file_name().to_string_lossy(), sz));
            }
        }
        s
    };
    eprintln!("A breakdown: {}", breakdown(a.store.vault_root()));
    eprintln!("B breakdown: {}", breakdown(b.store.vault_root()));

    // After 100 sequential edits & syncs, Plan B GC must keep at most 4 `.note.json` files
    // (CURRENT + PREVIOUS) and total vault size well under 512 KB (nowhere near old 133 MB!).
    assert!(
        a_notes <= 4,
        "A accumulated too many note files: {a_notes} (total {a_bytes} bytes)"
    );
    assert!(
        b_notes <= 4,
        "B accumulated too many note files: {b_notes} (total {b_bytes} bytes)"
    );
    assert!(
        a_bytes < 512 * 1024 && b_bytes < 512 * 1024,
        "vault bloated unexpectedly: A={a_bytes}B, B={b_bytes}B"
    );
    assert_eq!(
        a.store.load_sheet(&id).unwrap().text_string(),
        b.store.load_sheet(&id).unwrap().text_string()
    );
}

#[test]
fn rejects_unrelated_non_empty_vaults_with_mismatched_library_id() {
    let a = TestPeer::new("VaultA");
    let b = TestPeer::new("VaultB");
    a.create_note("# Only in A");
    b.create_note("# Only in B");

    let err = sanxiu_sync::sync_with_peer(&a.store, &b.addr(), &a.lock).unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("library_id mismatch"),
        "expected library_id mismatch error, got: {msg}"
    );
}

#[test]
fn concurrent_offline_group_creation_converges_without_order_key_collision() {
    let a = TestPeer::new("PeerA");
    let b = TestPeer::new("PeerB");

    // Join B into A's library first so both share library_id.
    a.create_note("# Seed");
    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(80));

    // Both peers create new top-level groups offline with potentially colliding order keys.
    let repo_a = sanxiu_store::library::LibraryRepository::new(a.store.db_path());
    let repo_b = sanxiu_store::library::LibraryRepository::new(b.store.db_path());
    let ga = repo_a
        .create_group(FolderId(uuid::Uuid::new_v4().to_string()), "GroupFromA", None)
        .unwrap();
    let gb = repo_b
        .create_group(FolderId(uuid::Uuid::new_v4().to_string()), "GroupFromB", None)
        .unwrap();

    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(120));

    let groups_a: Vec<String> = repo_a
        .list_groups()
        .unwrap()
        .into_iter()
        .map(|g| g.id.0)
        .collect();
    let groups_b: Vec<String> = repo_b
        .list_groups()
        .unwrap()
        .into_iter()
        .map(|g| g.id.0)
        .collect();
    assert!(groups_a.contains(&ga.id.0) && groups_a.contains(&gb.id.0));
    assert!(groups_b.contains(&ga.id.0) && groups_b.contains(&gb.id.0));
}

#[test]
fn hlc_observe_clamps_extreme_forward_clock_skew() {
    use sanxiu_sync::hlc::{Hlc, physical_now_ms};
    let mut local = Hlc::zero();
    let now = physical_now_ms();
    let malicious_remote = Hlc {
        wall_ms: now + 365 * 24 * 60 * 60 * 1000, // +1 year in future
        counter: 99,
        device_id: "dev-skew".into(),
    };
    local.observe(&malicious_remote, "dev-a");
    // Clamped to at most ~24h ahead of physical_now_ms()
    assert!(
        local.wall_ms <= now + 24 * 60 * 60 * 1000 + 5_000,
        "HLC wall_ms was poisoned: {}",
        local.wall_ms
    );
}

#[test]
fn empty_fresh_vault_joins_existing_peers_without_conflicts() {
    let a = TestPeer::new("Ubuntu");
    let b = TestPeer::new("Mac mini");
    let real_note = a.create_note("# Real Work\nImportant thoughts");
    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(80));

    // Brand-new third installation with a completely empty vault.
    let c = TestPeer::new("Fresh Laptop");

    let r1 = c.sync_to(&a.addr());
    assert!(r1.conflicts_created.is_empty());
    std::thread::sleep(Duration::from_millis(80));

    let r2 = c.sync_to(&b.addr());
    assert!(r2.conflicts_created.is_empty());
    assert!(r2.already_up_to_date, "second peer should already be up to date");

    let expected = BTreeMap::from([(real_note.0, "# Real Work\nImportant thoughts".to_owned())]);
    assert_eq!(note_texts(&a), expected);
    assert_eq!(note_texts(&b), expected);
    assert_eq!(note_texts(&c), expected);
}

#[test]
fn offline_50_edits_fast_forward_without_false_conflict() {
    // Regression test for the old MAX_ANCESTRY=32 window overflow:
    // Peer A makes 50 offline edits while Peer B is asleep -> VersionVector MUST fast-forward!
    let a = TestPeer::new("WorkMac");
    let b = TestPeer::new("HomeLinux");

    let id = a.create_note("# Daily Log\n");
    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(80));

    for i in 0..50 {
        a.append_text(&id, &format!("line {i}\n"));
        // Simulate periodic manifest builds while B is offline.
        let _ = build_manifest(&a.store).unwrap();
    }

    let res = b.sync_to(&a.addr());
    assert!(
        res.conflicts_created.is_empty(),
        "50 offline edits must fast-forward cleanly, got conflicts: {:?}",
        res.conflicts_created
    );
    assert_eq!(note_texts(&a), note_texts(&b));
    assert_eq!(note_texts(&b).len(), 1);
}

#[test]
fn offline_peer_returns_offline_kind_and_supports_instant_cancel() {
    let a = TestPeer::new("Active");
    let mut b = TestPeer::new("Sleeping");
    let addr = b.addr();
    b.go_offline();

    let err = sync_with_peer(&a.store, &addr, &a.lock).unwrap_err();
    assert_eq!(err.kind, SyncErrorKind::Offline, "unexpected error: {err:?}");

    // Cancelled token returns Cancelled immediately without touching network.
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let err2 = sync_with_peer_cancellable(&a.store, &addr, &a.lock, Some(&cancel)).unwrap_err();
    assert_eq!(err2.kind, SyncErrorKind::Cancelled);
}

#[test]
fn purge_legacy_demo_conflicts_cleans_zombies_without_touching_real_notes() {
    let a = TestPeer::new("Cleanup");
    let real_id = a.create_note("# My Real Note\nDo not delete!");
    let legacy_src = "# 合上书，我还记得什么？\n## 先试着讲一遍\n主动回忆(fn)时，我才发现，有些概念读着很熟，自己却讲不清楚。\n\n## 给自己出一道题\n> 如果要教朋友一个刚学会的概念，我会举什么例子？\n\n- 合上资料，用自己的话解释一次。\n- 对照原文，补上刚才漏掉的条件。\n- 明天换个例子，再试一次。";
    let zombie1 = NoteId("demo-m03-conflict-aaaa1111bbbb2222".into());
    let zombie2 = NoteId("demo-m03-conflict-aaaa1111bbbb2222-conflict-cccc3333dddd4444".into());
    let edited_copy = NoteId("demo-m03-conflict-eeee5555ffff6666".into());

    a.store
        .create_sheet(
            NoteSnapshot::new(
                zombie1.clone(),
                FolderId("inbox".into()),
                &format!("<!-- 冲突副本 · 来自 Mac -->\n{legacy_src}"),
            ),
            now_unix_secs(),
        )
        .unwrap();
    a.store
        .create_sheet(
            NoteSnapshot::new(
                zombie2.clone(),
                FolderId("inbox".into()),
                &format!("<!-- 冲突副本 · 来自 Linux -->\n<!-- 冲突副本 · 来自 Mac -->\n{legacy_src}"),
            ),
            now_unix_secs(),
        )
        .unwrap();
    a.store
        .create_sheet(
            NoteSnapshot::new(
                edited_copy.clone(),
                FolderId("inbox".into()),
                &format!("<!-- 冲突副本 · 来自 Mac -->\n{legacy_src}\nMy extra edits"),
            ),
            now_unix_secs(),
        )
        .unwrap();

    let purged = purge_legacy_demo_conflicts(&a.store).unwrap();
    assert_eq!(purged, 2);

    let remaining = note_texts(&a);
    assert!(remaining.contains_key(&real_id.0));
    assert!(remaining.contains_key(&edited_copy.0));
    assert!(!remaining.contains_key(&zombie1.0));
    assert!(!remaining.contains_key(&zombie2.0));
}

#[test]
fn concurrent_conflict_with_different_created_at_never_cascades_across_three_peers() {
    let a = TestPeer::new("Ubuntu");
    let b = TestPeer::new("Mac mini");
    let c = TestPeer::new("Omarchy");

    let anchor = a.create_note("anchor");
    let _ = b.sync_to(&a.addr());
    std::thread::sleep(Duration::from_millis(80));
    let _ = c.sync_to(&b.addr());
    std::thread::sleep(Duration::from_millis(80));

    let shared = NoteId("shared-note-id".into());
    let make_doc = |peer: &TestPeer, ts: i64, suffix: &str| {
        let mut snap = NoteSnapshot::new(
            shared.clone(),
            FolderId("inbox".into()),
            &format!("Base text(fn)\n{suffix}"),
        );
        let fn_start = "Base text".len();
        snap.objects.push(InlineObject {
            id: ObjectId("fn-1".into()),
            start: ByteOffset(fn_start),
            end: ByteOffset(fn_start + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new("Footnote body"),
            },
        });
        peer.store.create_sheet(snap, ts).unwrap();
    };

    make_doc(&a, 1_700_001_000, "Edit from Ubuntu");
    std::thread::sleep(Duration::from_millis(5));
    make_doc(&b, 1_700_002_000, "Edit from Mac mini");
    std::thread::sleep(Duration::from_millis(5));
    make_doc(&c, 1_700_003_000, "Edit from Omarchy");

    let first = b.sync_to(&a.addr());
    assert_eq!(first.conflicts_created.len(), 1);
    std::thread::sleep(Duration::from_millis(80));
    let second = c.sync_to(&b.addr());
    assert_eq!(second.conflicts_created.len(), 1);
    std::thread::sleep(Duration::from_millis(80));

    for round in 0..4 {
        for r in [
            a.sync_to(&c.addr()),
            b.sync_to(&a.addr()),
            c.sync_to(&b.addr()),
            c.sync_to(&a.addr()),
            a.sync_to(&b.addr()),
            b.sync_to(&c.addr()),
        ] {
            assert!(
                r.conflicts_created.is_empty(),
                "round {round} spawned cascading conflict: {r:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let a_notes = note_texts(&a);
    let b_notes = note_texts(&b);
    let c_notes = note_texts(&c);
    assert_eq!(a_notes, b_notes);
    assert_eq!(a_notes, c_notes);
    assert_eq!(
        a_notes.len(),
        4,
        "expected anchor + primary + exactly 2 conflict copies, got: {:?}",
        a_notes.keys().collect::<Vec<_>>()
    );
    assert!(a_notes.contains_key(&anchor.0));
    assert!(a.sync_to(&b.addr()).already_up_to_date);
    assert!(b.sync_to(&c.addr()).already_up_to_date);
    assert!(c.sync_to(&a.addr()).already_up_to_date);
}

#[test]
fn relay_is_idempotent_and_save_user_config_preserves_causal_state() {
    let a = TestPeer::new("Existing");
    let _ = a.create_note("Existing note");

    let b = TestPeer::new("Independent");
    let note_b = b.create_note("# My personal draft");
    let err = sync_with_peer(&b.store, &a.addr(), &b.lock).unwrap_err();
    assert_eq!(err.kind, SyncErrorKind::LibraryMismatch);

    let ws = WorkspaceState {
        active_group_id: FolderId("inbox".into()),
        active_sheet_id: Some(note_b),
        caret_byte: 5,
        show_library: true,
        show_sheet_list: true,
    };
    update_local_relay(&b.store, &ws, None).unwrap();
    let (_, m1) = build_manifest(&b.store).unwrap();
    update_local_relay(&b.store, &ws, None).unwrap();
    let (_, m2) = build_manifest(&b.store).unwrap();
    assert_eq!(
        m1.summary_digest, m2.summary_digest,
        "unchanged relay must not tick HLC or change summary_digest"
    );

    let mut ui_stale = load_local_state(b.store.vault_root()).unwrap();
    ui_stale.notes.clear();
    ui_stale.device_name = "Renamed Device".into();
    let merged = save_user_config(b.store.vault_root(), &ui_stale).unwrap();
    assert_eq!(merged.device_name, "Renamed Device");
    assert!(
        !merged.notes.is_empty(),
        "save_user_config must preserve causal note state on disk"
    );
}
