//! Desktop application entrypoint wiring M01 EditorView + M02 WriterStore.

use gpui_kit::{AppContext, Bounds, WindowBounds, WindowOptions, px, size};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot, SubDocument,
};
use writer_store::writer_queue::WriterStore;
use writer_ui::{editor_element::EditorView, editor_session::EditorSession};

fn data_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("writer");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/writer");
    }
    PathBuf::from("./writer-data")
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn load_or_seed_demo_sheet(store: &WriterStore) -> SheetSnapshot {
    let demo_id = SheetId("demo-m01".into());
    if let Ok(existing) = store.load_sheet(&demo_id) {
        return existing;
    }

    let text = "中A🙂尾：雨(fn)停之后，清晨的船靠了岸。\n第二段用于测试跨段选择、中文 Fcitx5 输入、撤销重做与重启恢复。";
    let fn_start = text.find("(fn)").expect("demo marker");
    let mut snap = SheetSnapshot::new(demo_id, GroupId("inbox".into()), text);
    snap.objects.push(InlineObject {
        id: ObjectId("fn-demo-1".into()),
        start: ByteOffset(fn_start),
        end: ByteOffset(fn_start + 4),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("清晨港口记录"),
        },
    });
    let _ = store.create_sheet(snap.clone(), now_secs());
    snap
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into());
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let x11 = std::env::var("DISPLAY").unwrap_or_default();
    let root = data_dir();
    tracing::info!(
        "starting writer M00-M02 | session={session_type} wayland={wayland} display={x11} data={}",
        root.display()
    );

    let store = WriterStore::open(&root).expect("open writer SQLite store");
    let initial_sheet = load_or_seed_demo_sheet(&store);
    let sheet_id = initial_sheet.id.clone();

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let bounds = Bounds::centered(None, size(px(960.0), px(640.0)), cx);
        let window_opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };

        let store_ref = std::sync::Arc::new(store);
        gpui_kit::open_window(window_opts, cx, move |_window, cx| {
            let session = cx.new(|cx| EditorSession::new(initial_sheet.clone(), cx));
            let store_for_obs = store_ref.clone();
            let sheet_id_obs = sheet_id.clone();
            cx.observe(&session, move |sess, cx| {
                let pending = sess.update(cx, |s, _| s.last_tx.take());
                if let Some(tx) = pending
                    && let Err(err) =
                        store_for_obs.commit_transaction(sheet_id_obs.clone(), tx, now_secs())
                {
                    tracing::warn!("persist transaction error: {err}");
                }
            })
            .detach();
            cx.new(|_| EditorView::new(session, 640.0))
        })
        .detach();
    });
}
