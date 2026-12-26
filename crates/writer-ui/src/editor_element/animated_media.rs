//! Pure-Rust interactive media player for:
//! 1. **Animated raster images**: Animated WebP (`.webp`), APNG (`.png`), and GIF (`.gif`)
//!    via `image::AnimationDecoder` (zero C++ dependencies, zero script execution).
//! 2. **Step-SVG diagrams**: Standard `.svg` files annotated with `data-step="k" | "k.." | "a..b"`
//!    (and optional `data-label="..."`), rendered per step via `roxmltree` + `resvg`.
//!
//! Static images and ordinary SVGs return `MetadataState::Static` and fall through to the
//! standard static image renderer with zero extra UI chrome.

use super::EditorView;
use gpui_kit::{App, AppContext, Context, RenderImage, Window};
use image::{AnimationDecoder, ImageDecoder};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    io::{Cursor, Read},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock, Mutex, OnceLock, Weak, mpsc},
    time::{Duration, Instant},
};

const PIXEL_BUDGET: usize = 48 << 20;
const MAX_ACTIVE: usize = 6;
const MAX_FILE_BYTES: u64 = 32 << 20;
const MAX_DIMENSION: u32 = 4096;
const MAX_FRAMES: usize = 900;
const MAX_STEPS: usize = 200;
const MAX_DECODED_BYTES: usize = 64 << 20;
const DEFAULT_FRAME_DELAY_MS: u32 = 100;
const DEFAULT_STEP_DELAY_MS: u32 = 1500;

/// Fast extension check to avoid probing formats that cannot be animated or Step-SVG.
pub(super) fn might_be_animated(src: &str) -> bool {
    let lower = src.to_ascii_lowercase();
    lower.ends_with(".webp")
        || lower.ends_with(".png")
        || lower.ends_with(".gif")
        || lower.ends_with(".svg")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MediaKind {
    AnimatedRaster,
    StepSvg,
}

#[derive(Debug, Clone)]
pub(super) struct MediaInfo {
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    pub total_frames: u32,
    /// Per-frame / per-step display duration in milliseconds.
    pub delays_ms: Vec<u32>,
    /// Optional per-step labels (populated for Step-SVG `data-label`).
    pub step_labels: Vec<Option<String>>,
}

impl MediaInfo {
    pub(super) fn step_label(&self, frame_zero_based: u32) -> Option<&str> {
        self.step_labels
            .get(frame_zero_based as usize)
            .and_then(|s| s.as_deref())
    }
}

/// Supported playback speed multipliers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Speed {
    Quarter,
    Half,
    Normal,
    Double,
}

impl Default for Speed {
    fn default() -> Self {
        Self::Normal
    }
}

impl Speed {
    pub(super) fn next(self) -> Self {
        match self {
            Self::Quarter => Self::Half,
            Self::Half => Self::Normal,
            Self::Normal => Self::Double,
            Self::Double => Self::Quarter,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Quarter => "0.25x",
            Self::Half => "0.5x",
            Self::Normal => "1x",
            Self::Double => "2x",
        }
    }

    fn scale_ms(self, delay_ms: u32) -> u64 {
        let base = delay_ms.max(16) as u64;
        match self {
            Self::Quarter => base * 4,
            Self::Half => base * 2,
            Self::Normal => base,
            Self::Double => (base / 2).max(16),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    First,
    Previous,
    Toggle,
    Next,
    Last,
    CycleSpeed,
}

// ---------------------------------------------------------------------------
// Step-SVG parsing & byte-offset `display="none"` filtering
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepRule {
    Single(u32),
    From(u32),
    Range(u32, u32),
}

impl StepRule {
    fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if let Some((start_s, end_s)) = s.split_once("..") {
            let start = start_s.trim().parse::<u32>().ok()?;
            if start == 0 {
                return None;
            }
            let end_s = end_s.trim();
            if end_s.is_empty() {
                Some(Self::From(start))
            } else {
                let end = end_s.parse::<u32>().ok()?;
                (end >= start).then_some(Self::Range(start, end))
            }
        } else {
            let single = s.parse::<u32>().ok()?;
            (single > 0).then_some(Self::Single(single))
        }
    }

    fn matches(self, step: u32) -> bool {
        match self {
            Self::Single(k) => step == k,
            Self::From(k) => step >= k,
            Self::Range(a, b) => step >= a && step <= b,
        }
    }

    fn max_step(self) -> u32 {
        match self {
            Self::Single(k) | Self::From(k) => k,
            Self::Range(_, b) => b,
        }
    }

    fn anchor_step(self) -> u32 {
        match self {
            Self::Single(k) | Self::From(k) | Self::Range(k, _) => k,
        }
    }
}

#[derive(Debug, Clone)]
struct StepElement {
    /// Byte offset inside the SVG source where ` display="none"` can be injected
    /// right before the closing `>` or `/>` of the element's opening tag.
    insert_at: usize,
    rule: StepRule,
}

#[derive(Debug, Clone)]
struct StepSvgDoc {
    source: String,
    width: u32,
    height: u32,
    steps: Vec<u32>,
    labels: Vec<Option<String>>,
    elements: Vec<StepElement>,
}

fn find_opening_tag_insert_pos(source: &str, node_range: std::ops::Range<usize>) -> Option<usize> {
    let slice = source.get(node_range.clone())?;
    let bytes = slice.as_bytes();
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => {
                let pos = if i > 0 && bytes[i - 1] == b'/' {
                    i - 1
                } else {
                    i
                };
                return Some(node_range.start + pos);
            }
            None => {}
        }
    }
    None
}

fn parse_step_svg(bytes: &[u8]) -> Option<StepSvgDoc> {
    let source = std::str::from_utf8(bytes).ok()?;
    let doc = roxmltree::Document::parse(source).ok()?;
    let mut elements = Vec::new();
    let mut max_step = 0u32;
    let mut labels_by_step: BTreeMap<u32, String> = BTreeMap::new();

    for node in doc.descendants().filter(|n| n.is_element()) {
        let Some(raw_step) = node.attribute("data-step") else {
            continue;
        };
        let Some(rule) = StepRule::parse(raw_step) else {
            continue;
        };
        let Some(insert_at) = find_opening_tag_insert_pos(source, node.range()) else {
            continue;
        };
        max_step = max_step.max(rule.max_step());
        if let Some(label) = node
            .attribute("data-label")
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            labels_by_step
                .entry(rule.anchor_step())
                .or_insert_with(|| label.to_owned());
        }
        elements.push(StepElement { insert_at, rule });
    }

    if elements.is_empty() || max_step < 2 || max_step as usize > MAX_STEPS {
        return None;
    }

    // Parse once with usvg to read intrinsic dimensions cleanly.
    let tree = resvg::usvg::Tree::from_str(source, &svg_options()).ok()?;
    let size = tree.size();
    let width = (size.width().ceil() as u32).clamp(1, MAX_DIMENSION);
    let height = (size.height().ceil() as u32).clamp(1, MAX_DIMENSION);

    let steps: Vec<u32> = (1..=max_step).collect();
    let labels: Vec<Option<String>> = steps
        .iter()
        .map(|s| labels_by_step.get(s).cloned())
        .collect();

    Some(StepSvgDoc {
        source: source.to_owned(),
        width,
        height,
        steps,
        labels,
        elements,
    })
}

fn svg_options() -> resvg::usvg::Options<'static> {
    static FONTDB: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    let db = FONTDB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    });
    resvg::usvg::Options {
        fontdb: Arc::clone(db),
        ..Default::default()
    }
}

fn render_step_svg_source(doc: &StepSvgDoc, step_index: u32) -> String {
    let step_number = doc
        .steps
        .get(step_index as usize)
        .copied()
        .unwrap_or(1);
    let mut hidden: Vec<usize> = doc
        .elements
        .iter()
        .filter(|el| !el.rule.matches(step_number))
        .map(|el| el.insert_at)
        .collect();
    hidden.sort_unstable_by(|a, b| b.cmp(a));
    hidden.dedup();
    let mut out = doc.source.clone();
    for pos in hidden {
        if out.is_char_boundary(pos) {
            out.insert_str(pos, " display=\"none\"");
        }
    }
    out
}

fn render_step_svg_bgra(doc: &StepSvgDoc, step_index: u32, bounds: (u32, u32)) -> Option<(u32, u32, Vec<u8>)> {
    let filtered = render_step_svg_source(doc, step_index);
    let tree = resvg::usvg::Tree::from_str(&filtered, &svg_options()).ok()?;
    let w = bounds.0.clamp(1, MAX_DIMENSION);
    let h = bounds.1.clamp(1, MAX_DIMENSION);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)?;
    let sx = w as f32 / tree.size().width().max(1.0);
    let sy = h as f32 / tree.size().height().max(1.0);
    let scale = sx.min(sy);
    let tx = (w as f32 - tree.size().width() * scale) * 0.5;
    let ty = (h as f32 - tree.size().height() * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // Convert premultiplied RGBA from tiny_skia into straight BGRA for GPUI RenderImage.
    let mut bgra = Vec::with_capacity(pixmap.data().len());
    for px in pixmap.data().chunks_exact(4) {
        let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
        if a == 0 {
            bgra.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            bgra.extend_from_slice(&[b, g, r, 255]);
        } else {
            let a16 = a as u16;
            let ur = ((r as u16 * 255) / a16).min(255) as u8;
            let ug = ((g as u16 * 255) / a16).min(255) as u8;
            let ub = ((b as u16 * 255) / a16).min(255) as u8;
            bgra.extend_from_slice(&[ub, ug, ur, a]);
        }
    }
    Some((w, h, bgra))
}

// ---------------------------------------------------------------------------
// Animated Raster (WebP / APNG / GIF) decoding
// ---------------------------------------------------------------------------

struct DecodedRaster {
    width: u32,
    height: u32,
    /// Pre-converted straight BGRA frames + per-frame delay in ms.
    frames: Vec<(Vec<u8>, u32)>,
}

fn delay_to_ms(delay: image::Delay) -> u32 {
    let (num, den) = delay.numer_denom_ms();
    if den == 0 || num == 0 {
        DEFAULT_FRAME_DELAY_MS
    } else {
        (num / den).clamp(16, 60_000)
    }
}

fn collect_frames<'a>(
    frames_iter: image::Frames<'a>,
    width: u32,
    height: u32,
) -> Option<DecodedRaster> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return None;
    }
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    for frame_res in frames_iter {
        if frames.len() >= MAX_FRAMES {
            break;
        }
        let frame = frame_res.ok()?;
        let delay_ms = delay_to_ms(frame.delay());
        let rgba = frame.into_buffer();
        let mut bgra = rgba.into_raw();
        if bgra.len() != (width as usize) * (height as usize) * 4 {
            return None;
        }
        total_bytes = total_bytes.saturating_add(bgra.len());
        if total_bytes > MAX_DECODED_BYTES {
            return None;
        }
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        frames.push((bgra, delay_ms));
    }
    if frames.len() < 2 {
        return None;
    }
    Some(DecodedRaster {
        width,
        height,
        frames,
    })
}

fn decode_animated_raster(bytes: &[u8]) -> Option<DecodedRaster> {
    // 1. Animated WebP (RIFF....WEBP)
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let dec = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
        if !dec.has_animation() {
            return None;
        }
        let (w, h) = dec.dimensions();
        return collect_frames(dec.into_frames(), w, h);
    }
    // 2. APNG (\x89PNG\r\n\x1a\n)
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        let dec = image::codecs::png::PngDecoder::new(Cursor::new(bytes)).ok()?;
        if !dec.is_apng().ok()? {
            return None;
        }
        let (w, h) = dec.dimensions();
        let apng = dec.apng().ok()?;
        return collect_frames(apng.into_frames(), w, h);
    }
    // 3. Animated GIF (GIF87a / GIF89a)
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        let dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
        let (w, h) = dec.dimensions();
        return collect_frames(dec.into_frames(), w, h);
    }
    None
}

enum MediaPlayer {
    Raster(DecodedRaster),
    StepSvg(StepSvgDoc),
}

impl MediaPlayer {
    fn open(bytes: &[u8]) -> Option<Self> {
        if let Some(raster) = decode_animated_raster(bytes) {
            return Some(Self::Raster(raster));
        }
        if let Some(svg) = parse_step_svg(bytes) {
            return Some(Self::StepSvg(svg));
        }
        None
    }

    fn info(&self) -> MediaInfo {
        match self {
            Self::Raster(r) => MediaInfo {
                kind: MediaKind::AnimatedRaster,
                width: r.width,
                height: r.height,
                total_frames: r.frames.len() as u32,
                delays_ms: r.frames.iter().map(|(_, d)| *d).collect(),
                step_labels: vec![None; r.frames.len()],
            },
            Self::StepSvg(s) => MediaInfo {
                kind: MediaKind::StepSvg,
                width: s.width,
                height: s.height,
                total_frames: s.steps.len() as u32,
                delays_ms: vec![DEFAULT_STEP_DELAY_MS; s.steps.len()],
                step_labels: s.labels.clone(),
            },
        }
    }

    fn render_bgra(&self, frame: u32, bounds: (u32, u32)) -> Option<(u32, u32, Vec<u8>)> {
        match self {
            Self::Raster(r) => {
                let (bgra, _) = r.frames.get(frame as usize)?;
                Some((r.width, r.height, bgra.clone()))
            }
            Self::StepSvg(s) => render_step_svg_bgra(s, frame, bounds),
        }
    }
}

fn read_regular_bounded(path: &Path) -> Option<Vec<u8>> {
    let file = writer_store::assets::open_regular(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return None;
    }
    Some(bytes)
}

fn inspect_media(path: &Path) -> Option<MediaInfo> {
    let bytes = read_regular_bounded(path)?;
    MediaPlayer::open(&bytes).map(|p| p.info())
}

// ---------------------------------------------------------------------------
// Surface budget & dedicated worker thread (48 MiB budget, max 6 active cards)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Budget {
    bytes: usize,
    active: usize,
    waiting: Vec<async_channel::Sender<()>>,
}

static BUDGET: LazyLock<Mutex<Budget>> = LazyLock::new(Mutex::default);

struct Surface {
    bounds: (u32, u32),
    bytes: usize,
}

impl Surface {
    fn reserve(mut bounds: (u32, u32)) -> Result<Arc<Self>, async_channel::Receiver<()>> {
        let mut budget = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        if budget.active < MAX_ACTIVE {
            loop {
                let bytes = bounds.0 as usize * bounds.1 as usize * 8;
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
        let (send, receive) = async_channel::bounded(1);
        budget.waiting.retain(|sender| !sender.is_closed());
        budget.waiting.push(send);
        Err(receive)
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let mut budget = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        budget.bytes = budget.bytes.saturating_sub(self.bytes);
        budget.active = budget.active.saturating_sub(1);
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

static WORKER: LazyLock<mpsc::SyncSender<Request>> = LazyLock::new(|| {
    let (sender, receiver) = mpsc::sync_channel::<Request>(MAX_ACTIVE);
    let _ = std::thread::Builder::new()
        .name("editor-media".into())
        .spawn(move || {
            let mut players = Vec::<(Weak<Surface>, MediaPlayer)>::new();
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
                            let bytes = read_regular_bounded(&request.path)?;
                            let player = MediaPlayer::open(&bytes)?;
                            players.push((request.surface.clone(), player));
                            &mut players.last_mut()?.1
                        }
                    };
                    let (w, h, bgra) = player.render_bgra(request.frame, surface.bounds)?;
                    let pixels = image::RgbaImage::from_raw(w, h, bgra)?;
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

// ---------------------------------------------------------------------------
// Playback clock (supports variable per-frame delays & speed multipliers)
// ---------------------------------------------------------------------------

struct Playback {
    paused: bool,
    frame: u32,
    speed: Speed,
    last_advance: Option<Instant>,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            paused: false,
            frame: 0,
            speed: Speed::Normal,
            last_advance: None,
        }
    }
}

impl Playback {
    fn act(&mut self, action: Action, count: u32) {
        match action {
            Action::CycleSpeed => {
                self.speed = self.speed.next();
                self.last_advance = None;
            }
            Action::Toggle => {
                self.paused = !self.paused;
                self.last_advance = None;
            }
            Action::First => {
                self.paused = true;
                self.last_advance = None;
                self.frame = 0;
            }
            Action::Last => {
                self.paused = true;
                self.last_advance = None;
                self.frame = count.saturating_sub(1);
            }
            Action::Previous => {
                self.paused = true;
                self.last_advance = None;
                self.frame = self.frame.saturating_sub(1);
            }
            Action::Next => {
                self.paused = true;
                self.last_advance = None;
                self.frame = (self.frame + 1).min(count.saturating_sub(1));
            }
        }
    }

    fn target(&mut self, now: Instant, info: &MediaInfo) -> (u32, Option<Duration>) {
        if self.paused || info.total_frames <= 1 {
            return (self.frame, None);
        }
        let started = *self.last_advance.get_or_insert(now);
        let cur_delay = info
            .delays_ms
            .get(self.frame as usize)
            .copied()
            .unwrap_or(DEFAULT_FRAME_DELAY_MS);
        let target_dur = Duration::from_millis(self.speed.scale_ms(cur_delay));
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= target_dur {
            let next_frame = (self.frame + 1) % info.total_frames;
            self.frame = next_frame;
            self.last_advance = Some(now);
            let next_delay = info
                .delays_ms
                .get(next_frame as usize)
                .copied()
                .unwrap_or(DEFAULT_FRAME_DELAY_MS);
            (
                next_frame,
                Some(Duration::from_millis(self.speed.scale_ms(next_delay))),
            )
        } else {
            (self.frame, Some(target_dur - elapsed))
        }
    }
}

// ---------------------------------------------------------------------------
// Per-editor cache & GPUI integration
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Entry {
    used: bool,
    inspecting: bool,
    /// `None` = not probed yet; `Some(None)` = static/unsupported; `Some(Some(info))` = interactive media.
    info: Option<Option<MediaInfo>>,
    clock: Playback,
    image: Option<Arc<RenderImage>>,
    shown: Option<u32>,
    surface: Option<Arc<Surface>>,
    desired: Option<(u32, u32)>,
    visible: Rc<Cell<Option<(u32, u32)>>>,
    pending: bool,
    seek: u64,
    failed: bool,
    limited: bool,
    wake: Option<gpui_kit::Task<()>>,
    generation: Rc<()>,
}

impl Entry {
    fn stop(&mut self, cx: &mut App) {
        if let Some(old) = self.image.take() {
            cx.drop_image(old, None);
        }
        self.clock.last_advance = None;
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
                if let Some(entry) = view.animated_media_cache.get_mut().entries.get_mut(&key)
                    && Rc::ptr_eq(&entry.generation, &generation)
                {
                    if let Some(job) = entry.wake.take() {
                        job.detach();
                    }
                    if entry.surface.is_some() {
                        entry.dispatch(&key, cx);
                    } else {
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
                let Some(entry) = view.animated_media_cache.get_mut().entries.get_mut(&key) else {
                    return;
                };
                if !Rc::ptr_eq(&entry.generation, &generation) {
                    return;
                }
                entry.pending = false;
                if seek != entry.seek {
                    entry.dispatch(&key, cx);
                    return;
                }
                if let Some(image) = result {
                    if let Some(old) = entry.image.replace(image) {
                        cx.drop_image(old, None);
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
    pub speed: Speed,
    pub failed: bool,
    pub limited: bool,
    pub visible: Rc<Cell<Option<(u32, u32)>>>,
}

pub(super) enum MetadataState {
    Pending,
    Ready(MediaInfo),
    Static,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: HashMap<PathBuf, Entry>,
    inspecting: usize,
}

impl Cache {
    pub(super) fn ready(&self, path: &Path) -> Option<MediaInfo> {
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
            let task = cx.background_spawn(async move { inspect_media(&input) });
            cx.spawn(async move |view, cx| {
                let result = task.await;
                let _ = view.update(cx, |view, cx| {
                    let cache = view.animated_media_cache.get_mut();
                    cache.inspecting = cache.inspecting.saturating_sub(1);
                    if let Some(entry) = cache.entries.get_mut(&key)
                        && Rc::ptr_eq(&entry.visible, &identity)
                    {
                        if let Some(ref info) = result
                            && info.kind == MediaKind::StepSvg
                        {
                            // Step-SVG starts paused on Step 1 so learners advance deliberately.
                            entry.clock.paused = true;
                        }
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
            Some(None) => MetadataState::Static,
            None => MetadataState::Pending,
        }
    }

    pub(super) fn display(&self, path: &Path) -> Option<Display> {
        let entry = self.entries.get(path)?;
        Some(Display {
            image: entry.image.clone(),
            playing: !entry.clock.paused,
            current: entry.shown.unwrap_or(entry.clock.frame) + 1,
            speed: entry.clock.speed,
            failed: entry.failed,
            limited: entry.limited,
            visible: entry.visible.clone(),
        })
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
    info: &MediaInfo,
    width: f32,
    height: f32,
    scale: f32,
    expanded: bool,
) -> (u32, u32) {
    let scale = scale.clamp(1.0, 2.0);
    let max_w = (width * scale).max(1.0);
    let max_h = (height * scale).max(1.0);
    let mut factor = (max_w / info.width.max(1) as f32).min(max_h / info.height.max(1) as f32);
    if !expanded {
        factor = factor.min(1.0);
    }
    let w = ((info.width as f32 * factor).round() as u32).clamp(1, MAX_DIMENSION);
    let h = ((info.height as f32 * factor).round() as u32).clamp(1, MAX_DIMENSION);
    (w, h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, Rgba, RgbaImage};

    #[test]
    fn step_rule_parses_single_from_and_range() {
        assert_eq!(StepRule::parse("1"), Some(StepRule::Single(1)));
        assert_eq!(StepRule::parse("2.."), Some(StepRule::From(2)));
        assert_eq!(StepRule::parse("2..4"), Some(StepRule::Range(2, 4)));
        assert_eq!(StepRule::parse("0"), None);
        assert_eq!(StepRule::parse("4..2"), None);
        assert_eq!(StepRule::parse("abc"), None);

        assert!(StepRule::From(2).matches(2));
        assert!(StepRule::From(2).matches(5));
        assert!(!StepRule::From(2).matches(1));
        assert!(StepRule::Range(2, 3).matches(2));
        assert!(StepRule::Range(2, 3).matches(3));
        assert!(!StepRule::Range(2, 3).matches(4));
    }

    #[test]
    fn step_svg_renders_distinct_steps_and_ignores_static_svg() {
        let static_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="red"/></svg>"#;
        assert!(parse_step_svg(static_svg).is_none());

        let step_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
            <rect width="64" height="64" fill="white"/>
            <g data-step="1.." data-label="Step 1: Base"><rect x="0" y="0" width="32" height="64" fill="#ff0000"/></g>
            <g data-step="2.." data-label="Step 2: Overlap"><rect x="32" y="0" width="32" height="64" fill="#0000ff"/></g>
        </svg>"##;
        let doc = parse_step_svg(step_svg).expect("valid step svg");
        assert_eq!(doc.steps, vec![1, 2]);
        assert_eq!(doc.labels[0].as_deref(), Some("Step 1: Base"));
        assert_eq!(doc.labels[1].as_deref(), Some("Step 2: Overlap"));

        let (_, _, px1) = render_step_svg_bgra(&doc, 0, (64, 64)).expect("step 1 pixels");
        let (_, _, px2) = render_step_svg_bgra(&doc, 1, (64, 64)).expect("step 2 pixels");
        assert_ne!(px1, px2, "step 1 and step 2 must produce distinct pixels");
    }

    #[test]
    fn animated_gif_decodes_frames_and_playback_respects_speed() {
        let mut buf = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut buf);
            let f1 = RgbaImage::from_pixel(16, 16, Rgba([255, 0, 0, 255]));
            let f2 = RgbaImage::from_pixel(16, 16, Rgba([0, 255, 0, 255]));
            enc.encode_frame(Frame::from_parts(f1, 0, 0, Delay::from_numer_denom_ms(100, 1)))
                .unwrap();
            enc.encode_frame(Frame::from_parts(f2, 0, 0, Delay::from_numer_denom_ms(200, 1)))
                .unwrap();
        }
        let player = MediaPlayer::open(&buf).expect("animated gif");
        let info = player.info();
        assert_eq!(info.kind, MediaKind::AnimatedRaster);
        assert_eq!(info.total_frames, 2);
        assert_eq!(info.width, 16);
        assert_eq!(info.height, 16);

        let (_, _, bgra0) = player.render_bgra(0, (16, 16)).unwrap();
        let (_, _, bgra1) = player.render_bgra(1, (16, 16)).unwrap();
        assert_ne!(bgra0, bgra1);

        let mut pb = Playback::default();
        pb.act(Action::CycleSpeed, 2);
        assert_eq!(pb.speed, Speed::Double);
        assert_eq!(pb.speed.scale_ms(100), 50);
    }
}
