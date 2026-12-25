//! Render only the source frame requested by a visible editor card. Neither
//! playback nor seeking depends on a writable directory or raster sidecars.
use super::EditorView;
use crate::preview::{DotLottiePreview, inspect_dotlottie};
use gpui_kit::{App, AppContext, Context, RenderImage, Window};
use std::{
    cell::Cell,
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock, Mutex, Weak, mpsc},
    time::{Duration, Instant},
};
use writer_io::dotlottie::MemoryPlayer;

const PIXEL_BUDGET: usize = 48 << 20;
const MAX_ACTIVE: usize = 6;

#[derive(Default)]
struct Budget {
    bytes: usize,
    active: usize,
    waiting: Vec<async_channel::Sender<()>>,
}

static BUDGET: LazyLock<Mutex<Budget>> = LazyLock::new(Mutex::default);

/// Charge the output, pending frame and native drawing surface together.
/// Both editor panes draw from the same budget.
struct Surface {
    bounds: (u32, u32),
    bytes: usize,
}

impl Surface {
    fn reserve(mut bounds: (u32, u32)) -> Result<Arc<Self>, async_channel::Receiver<()>> {
        let mut budget = BUDGET.lock().unwrap();
        if budget.active < MAX_ACTIVE {
            loop {
                let bytes = bounds.0 as usize * bounds.1 as usize * 12;
                if budget.bytes + bytes <= PIXEL_BUDGET {
                    budget.active += 1;
                    budget.bytes += bytes;
                    return Ok(Arc::new(Self { bounds, bytes }));
                }
                if bounds.0.max(bounds.1) <= 256 {
                    break;
                }
                bounds = ((bounds.0 / 2).max(1), (bounds.1 / 2).max(1));
            }
        }
        // An in-flight frame on the worker can retain the last slot briefly.
        // Subscribe under the same lock as release so no wakeup can be lost.
        let (send, receive) = async_channel::bounded(1);
        budget.waiting.retain(|sender| !sender.is_closed());
        budget.waiting.push(send);
        Err(receive)
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let mut budget = BUDGET.lock().unwrap();
        budget.bytes -= self.bytes;
        budget.active -= 1;
        let waiting = std::mem::take(&mut budget.waiting);
        drop(budget);
        for sender in waiting {
            let _ = sender.try_send(());
        }
    }
}

struct Request {
    path: PathBuf,
    surface: Weak<Surface>,
    frame: u32,
    reply: async_channel::Sender<Option<Arc<RenderImage>>>,
}

// Player owns thread-local native state. Create, seek and release it on the
// same worker. The weak keys let closed or scrolled-out views cancel work.
static WORKER: LazyLock<mpsc::SyncSender<Request>> = LazyLock::new(|| {
    let (sender, receiver) = mpsc::sync_channel::<Request>(MAX_ACTIVE);
    let _ = std::thread::Builder::new()
        .name("editor-lottie".into())
        .spawn(move || {
            let mut players = Vec::<(Weak<Surface>, MemoryPlayer)>::new();
            loop {
                let next = if players.is_empty() {
                    receiver
                        .recv()
                        .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                } else {
                    receiver.recv_timeout(Duration::from_millis(500))
                };
                players.retain(|(key, _)| key.strong_count() > 0);
                let request = match next {
                    Ok(req) => req,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => break,
                };
                let Some(surface) = request.surface.upgrade() else {
                    continue;
                };
                let output = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let player = match players
                        .iter_mut()
                        .find(|(key, _)| key.ptr_eq(&request.surface))
                    {
                        Some((_, player)) => player,
                        None => {
                            let player = open_player(&request.path, surface.bounds)?;
                            players.push((request.surface.clone(), player));
                            &mut players.last_mut()?.1
                        }
                    };
                    let (w, h) = player.size();
                    let pixels =
                        image::RgbaImage::from_raw(w, h, player.render_bgra(request.frame).ok()?)?;
                    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
                }))
                .unwrap_or(None);
                if output.is_none() {
                    players.retain(|(key, _)| !key.ptr_eq(&request.surface));
                }
                let _ = request.reply.try_send(output);
            }
        });
    sender
});

fn open_player(path: &Path, bounds: (u32, u32)) -> Option<MemoryPlayer> {
    const LIMIT: u64 = 128 << 20;
    let file = writer_store::assets::open_regular(path).ok()?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    MemoryPlayer::new(&bytes, bounds.0, bounds.1).ok()
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    First,
    Previous,
    Toggle,
    Next,
    Last,
}

#[derive(Default)]
struct Playback {
    paused: bool,
    frame: u32,
    anchor: Option<(Instant, u32)>,
}
impl Playback {
    fn act(&mut self, action: Action, count: u32) {
        self.anchor = None;
        self.paused = !matches!(action, Action::Toggle) || !self.paused;
        self.frame = match action {
            Action::First => 0,
            Action::Last => count - 1,
            Action::Previous => self.frame.saturating_sub(1),
            Action::Next => (self.frame + 1).min(count - 1),
            Action::Toggle => self.frame,
        };
    }

    fn target(&mut self, now: Instant, info: &DotLottiePreview) -> (u32, Option<Duration>) {
        if self.paused || info.total_frames <= 1 {
            return (self.frame, None);
        }
        let (start, first) = *self.anchor.get_or_insert((now, self.frame));
        let elapsed = now.saturating_duration_since(start);
        let rate = info.fps_milli.max(1) as u128;
        let steps = elapsed.as_nanos() * rate / 1_000_000_000_000;
        let frame = ((first as u128 + steps) % info.total_frames as u128) as u32;
        let next = ((steps + 1) * 1_000_000_000_000).div_ceil(rate);
        (
            frame,
            Some(Duration::from_nanos((next - elapsed.as_nanos()) as u64)),
        )
    }
}

#[derive(Default)]
struct Entry {
    used: bool,
    inspecting: bool,
    info: Option<Option<DotLottiePreview>>,
    clock: Playback,
    image: Option<Arc<RenderImage>>,
    shown: Option<u32>,
    surface: Option<Arc<Surface>>,
    desired: Option<(u32, u32)>,
    // Filled from actual prepaint bounds, after scroll and clipping.
    visible: Rc<Cell<Option<(u32, u32)>>>,
    pending: bool,
    seek: u64,
    failed: bool,
    limited: bool,
    wake: Option<gpui_kit::Task<()>>,
    // Old completions must not update a replacement entry or override a seek.
    generation: Rc<()>,
}

impl Entry {
    fn stop(&mut self, cx: &mut App) {
        if let Some(old) = self.image.take() {
            cx.drop_image(old, None);
        }
        self.clock.anchor = None;
        self.surface = None;
        self.desired = None;
        self.shown = None;
        self.pending = false;
        self.wake = None;
        self.generation = Rc::new(());
    }

    fn schedule(
        &mut self,
        path: &Path,
        ready: impl Future + 'static,
        cx: &mut Context<EditorView>,
    ) {
        let key = path.to_owned();
        let generation = self.generation.clone();
        self.wake = Some(cx.spawn(async move |view, cx| {
            let _ = ready.await;
            let _ = view.update(cx, |view, cx| {
                if let Some(entry) = view.dotlottie_cache.get_mut().entries.get_mut(&key)
                    && Rc::ptr_eq(&entry.generation, &generation)
                {
                    if let Some(job) = entry.wake.take() {
                        job.detach();
                    }
                    if entry.surface.is_some() {
                        entry.dispatch(&key, cx);
                    } else {
                        // Check the latest visible bounds before allocating.
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn dispatch(&mut self, path: &Path, cx: &mut Context<EditorView>) {
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let Some(Some(info)) = &self.info else { return };
        if self.pending || self.failed || self.wake.is_some() {
            return;
        }
        let (frame, delay) = if self.shown.is_none() {
            (self.clock.frame, None)
        } else {
            self.clock.target(Instant::now(), info)
        };
        if self.shown == Some(frame) {
            if let Some(delay) = delay {
                self.schedule(path, async_io::Timer::after(delay), cx);
            }
            return;
        }
        let (reply, receive) = async_channel::bounded(1);
        let key = path.to_owned();
        let request = Request {
            path: key.clone(),
            surface: Arc::downgrade(surface),
            frame,
            reply,
        };
        match WORKER.try_send(request) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                self.schedule(path, async_io::Timer::after(Duration::from_millis(16)), cx);
                return;
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.failed = true;
                cx.notify();
                return;
            }
        }
        self.pending = true;
        let seek = self.seek;
        let generation = self.generation.clone();
        cx.spawn(async move |view, cx| {
            let result = receive.recv().await.ok().flatten();
            let _ = view.update(cx, |view, cx| {
                let Some(entry) = view.dotlottie_cache.get_mut().entries.get_mut(&key) else {
                    return;
                };
                if !Rc::ptr_eq(&entry.generation, &generation) {
                    return;
                }
                entry.pending = false;
                if seek != entry.seek {
                    // A burst of seeks only submits the latest position after
                    // the current job completes. Never queue every keypress.
                    entry.dispatch(&key, cx);
                    return;
                }
                if let Some(image) = result {
                    if let Some(old) = entry.image.replace(image) {
                        cx.drop_image(old, None)
                    }
                    entry.shown = Some(frame);
                    entry.clock.frame = frame;
                } else {
                    entry.failed = true;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub(super) struct Display {
    pub image: Option<Arc<RenderImage>>,
    pub playing: bool,
    pub current: u32,
    pub failed: bool,
    pub limited: bool,
    pub visible: Rc<Cell<Option<(u32, u32)>>>,
}

pub(super) enum MetadataState {
    Pending,
    Ready(DotLottiePreview),
    Failed,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: HashMap<PathBuf, Entry>,
    inspecting: usize,
}

impl Cache {
    pub(super) fn ready(&self, path: &Path) -> Option<DotLottiePreview> {
        self.entries
            .get(path)
            .filter(|entry| entry.used)?
            .info
            .clone()
            .flatten()
    }

    pub(super) fn lookup_metadata(
        &mut self,
        path: &Path,
        cx: &mut Context<EditorView>,
    ) -> MetadataState {
        let entry = self.entries.entry(path.to_owned()).or_default();
        entry.used = true;
        if entry.info.is_none() && !entry.inspecting && self.inspecting < 2 {
            entry.inspecting = true;
            self.inspecting += 1;
            let key = path.to_owned();
            let input = key.clone();
            let identity = entry.visible.clone();
            let task = cx.background_spawn(async move { inspect_dotlottie(&input) });
            cx.spawn(async move |view, cx| {
                let result = task.await;
                let _ = view.update(cx, |view, cx| {
                    let cache = view.dotlottie_cache.get_mut();
                    cache.inspecting -= 1;
                    if let Some(entry) = cache.entries.get_mut(&key)
                        && Rc::ptr_eq(&entry.visible, &identity)
                    {
                        entry.info = Some(result);
                        entry.inspecting = false;
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        match &entry.info {
            Some(Some(info)) => MetadataState::Ready(info.clone()),
            Some(None) => MetadataState::Failed,
            None => MetadataState::Pending,
        }
    }

    pub(super) fn display(&self, path: &Path) -> Display {
        let entry = &self.entries[path];
        Display {
            image: entry.image.clone(),
            playing: !entry.clock.paused,
            current: entry.shown.unwrap_or(entry.clock.frame) + 1,
            failed: entry.failed,
            limited: entry.limited,
            visible: entry.visible.clone(),
        }
    }

    pub(super) fn act(&mut self, path: &Path, action: Action) {
        if let Some(entry) = self.entries.get_mut(path)
            && let Some(Some(info)) = &entry.info
        {
            entry.clock.act(action, info.total_frames);
            entry.wake = None;
            entry.seek = entry.seek.wrapping_add(1);
            entry.failed = false;
        }
    }

    pub(super) fn finish(&mut self, window: &Window, cx: &mut Context<EditorView>) {
        // Retire every hidden or resized surface before a newly visible card
        // (including the expanded reader) competes for the same budget.
        self.entries.retain(|_, entry| {
            if !std::mem::take(&mut entry.used) {
                entry.stop(cx);
                return false;
            }
            let desired = entry.visible.take().filter(|_| window.is_visible());
            if entry.desired != desired {
                entry.stop(cx);
                entry.desired = desired;
            }
            true
        });
        for (path, entry) in &mut self.entries {
            let Some(bounds) = entry.desired else {
                continue;
            };
            if entry.surface.is_none() && entry.wake.is_none() {
                match Surface::reserve(bounds) {
                    Ok(surface) => entry.surface = Some(surface),
                    Err(released) => entry.schedule(path, async move { released.recv().await }, cx),
                }
                let limited = entry.surface.is_none();
                if limited != entry.limited {
                    entry.limited = limited;
                    cx.notify();
                }
            }
            entry.dispatch(path, cx);
        }
    }

    pub(super) fn suspend(&mut self, cx: &mut App) {
        for entry in self.entries.values_mut() {
            entry.stop(cx);
        }
    }

    pub(super) fn release(&mut self, cx: &mut App) {
        self.suspend(cx);
        self.entries.clear();
    }

    pub(super) fn has_entries(&self) -> bool {
        !self.entries.is_empty()
    }
}

pub(super) fn fit(
    info: &DotLottiePreview,
    width: f32,
    height: f32,
    scale: f32,
    expanded: bool,
) -> (u32, u32) {
    let (w, h) = (info.width as f32, info.height as f32);
    let max_pixels = if expanded { 2_000_000. } else { 900_000. };
    let factor = (width * scale / w)
        .min(height * scale / h)
        .min((max_pixels / (w * h)).sqrt())
        .min(1.);
    (
        (w * factor).round().max(1.) as u32,
        (h * factor).round().max(1.) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor_session::EditorSession;
    use gpui_kit::{TestAppContext, WindowVisibility};
    use std::{
        fs,
        io::{Cursor, Write},
    };
    use writer_core::{GroupId, SheetId, SheetSnapshot};

    fn sample() -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("manifest.json", options).unwrap();
        zip.write_all(
            br#"{"version":"2","animations":[{"id":"demo"}],"initial":{"animation":"demo"}}"#,
        )
        .unwrap();
        zip.start_file("a/demo.json", options).unwrap();
        zip.write_all(br##"{"v":"5.7.0","fr":20,"ip":0,"op":150,"w":160,"h":90,"layers":[{"ind":1,"ty":1,"sw":160,"sh":90,"sc":"#ff8800","ip":0,"op":75,"st":0,"ks":{"o":{"a":0,"k":100},"r":{"a":0,"k":0},"p":{"a":0,"k":[0,0,0]},"a":{"a":0,"k":[0,0,0]},"s":{"a":0,"k":[100,100,100]}}}]}"##).unwrap();
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn source_clock_skips_over_late_frames_and_steps_exactly() {
        let info = writer_io::dotlottie::inspect_dotlottie_bytes(&sample())
            .unwrap()
            .animations
            .remove(0);
        let mut clock = Playback::default();
        let start = Instant::now();
        assert_eq!(
            clock.target(start, &info),
            (0, Some(Duration::from_millis(50)))
        );
        assert_eq!(clock.target(start + Duration::from_millis(169), &info).0, 3);
        assert_eq!(
            clock.target(start + Duration::from_millis(7500), &info).0,
            0
        );
        clock.act(Action::Next, 150);
        assert_eq!(
            clock.target(start + Duration::from_secs(50), &info),
            (1, None)
        );
        clock.act(Action::Last, 150);
        assert_eq!(clock.frame, 149);
        clock.act(Action::Toggle, 150);
        assert_eq!(clock.target(start, &info).0, 149);
        assert_eq!(clock.target(start + Duration::from_millis(50), &info).0, 0);
    }

    #[gpui_kit::test]
    fn visible_editor_seeks_in_memory_and_releases_hidden_frames(cx: &mut TestAppContext) {
        // The native Player deliberately runs outside the GPUI scheduler.
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let store = writer_store::writer_queue::WriterStore::open(dir.path()).unwrap();
        let asset = store
            .stage_editor_asset(
                &sample(),
                "application/zip+dotlottie",
                "测试 animation.lottie",
            )
            .unwrap();
        let path = store.assets().path_for(asset.hash());
        // Simulate a cold start. A replacement inode with the same content
        // must be verified on the background executor before playback.
        let replacement = dir.path().join("replacement");
        std::fs::copy(&path, &replacement).unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(
            writer_store::assets::cached_blob_path(store.assets().root(), asset.hash()).is_none()
        );
        let text = format!("Note\n![test](asset://{}.lottie)\n", asset.hash());
        let mut snapshot = SheetSnapshot::new(SheetId::generate(), GroupId("g".into()), &text);
        snapshot.bound_assets = std::collections::BTreeSet::from([asset.hash().to_owned()]).into();
        let session = cx.new(|c| EditorSession::new(snapshot, c));
        let (editor, v) = cx.add_window_view(|_, c| {
            let mut view = EditorView::new_observing(session.clone(), 480., c);
            view.asset_root = Some(store.assets().root().to_owned());
            view
        });
        let draw_until = |v: &mut gpui_kit::VisualTestContext, expected: Option<u32>| {
            for _ in 0..150 {
                v.run_until_parked();
                let ready = v.update(|w, c| {
                    w.draw(c).clear(c);
                    let cache = editor.read(c).dotlottie_cache.borrow();
                    cache.entries.get(&path).is_some_and(|entry| {
                        assert!(!entry.failed);
                        entry.image.is_some()
                            && entry
                                .shown
                                .is_some_and(|n| expected.map_or(n > 0, |target| n == target))
                    })
                });
                if ready {
                    return;
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            panic!("no rendered image for {expected:?}");
        };
        // A static first frame must not satisfy the playback check.
        draw_until(v, None);
        for (action, n) in [(Action::First, 0), (Action::Next, 1), (Action::Last, 149)] {
            v.update(|_, cx| {
                editor.update(cx, |view, cx| {
                    view.dotlottie_cache.get_mut().act(&path, action);
                    cx.notify();
                })
            });
            draw_until(v, Some(n));
        }
        let editor_focus = v.update(|w, c| {
            let focus = session.read(c).focus_handle.clone();
            w.focus(&focus, c);
            focus
        });
        let expand = v
            .debug_bounds("dotlottie-expand-1")
            .expect("expand control");
        v.simulate_click(expand.center(), Default::default());
        v.run_until_parked();
        v.update(|w, c| w.draw(c).clear(c));
        v.update(|_, cx| assert_eq!(editor.read(cx).dotlottie_viewer.as_ref(), Some(&path)));
        v.simulate_keystrokes("home right");
        draw_until(v, Some(1));
        for _ in 0..12 {
            v.simulate_keystrokes("right");
        }
        draw_until(v, Some(13));
        v.simulate_keystrokes("end escape");
        draw_until(v, Some(149));
        v.update(|w, _| assert!(editor_focus.is_focused(w)));
        v.simulate_visibility_change(WindowVisibility::Hidden);
        v.run_until_parked();
        v.update(|_, c| {
            let cache = editor.read(c).dotlottie_cache.borrow();
            let entry = &cache.entries[&path];
            assert!(entry.surface.is_none() && entry.image.is_none() && entry.wake.is_none());
            assert_eq!(entry.clock.frame, 149);
        });
        // Model briefly unavailable worker slots, with no playing animation
        // to redraw the editor and no user input to trigger another attempt.
        let mut held = Vec::new();
        while let Ok(surface) = Surface::reserve((160, 90)) {
            held.push(surface);
        }
        v.simulate_visibility_change(WindowVisibility::Visible);
        v.run_until_parked();
        v.update(|w, c| w.draw(c).clear(c));
        v.run_until_parked();
        v.update(|_, c| assert!(editor.read(c).dotlottie_cache.borrow().entries[&path].limited));
        drop(held);
        draw_until(v, Some(149));
        v.update(|_, cx| {
            editor.update(cx, |view, cx| {
                assert!(view.dotlottie_viewer.is_none());
                let cache = view.dotlottie_cache.get_mut();
                assert!(cache.entries[&path].clock.paused);
                assert!(
                    cache.entries[&path]
                        .image
                        .as_ref()
                        .unwrap()
                        .as_bytes(0)
                        .unwrap()
                        .iter()
                        .all(|&b| b == 0)
                );
                view.show_math_image_preview = false;
                cx.notify();
            })
        });
        v.run_until_parked();
        v.update(|w, c| w.draw(c).clear(c));
        v.run_until_parked();
        v.update(|_, cx| assert!(!editor.read(cx).dotlottie_cache.borrow().has_entries()));
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        assert_eq!(fs::read(&path).unwrap(), sample());
    }
}
