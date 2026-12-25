//! Safe inspection helpers for dotLottie v2 assets.
//!
//! Inspect a `.lottie` ZIP and render editor frames in memory. File-based
//! rendering remains available separately for explicit authoring exports.

mod memory;
pub use memory::MemoryPlayer;

use dotlottie_rs::{ColorSpace, Player};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use thiserror::Error;
use zip::ZipArchive;

const MAX_ENTRIES: usize = 512;
const MAX_ENTRY_BYTES: u64 = 8 * 1024 * 1024;
const MAX_UNCOMPRESSED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DIMENSION: u32 = 4096;
const MAX_FPS: f64 = 120.0;
const MAX_FRAMES: f64 = 900.0;
// dotlottie-lab keeps the preview at the source canvas size so text stays
// legible in a note. Allow the generated GIF cache to be larger than the
// archive itself while keeping an explicit bound for untrusted sidecars.
const MAX_PREVIEW_BYTES: u64 = 64 * 1024 * 1024;
const THORVG_CACHE_VERSION: &str = "thorvg-v2";
const PREVIEW_MAX_WIDTH: f32 = 1024.0;
const PREVIEW_MAX_HEIGHT: f32 = 768.0;
// GIF is a disposable compatibility preview. Keep the authoritative PNG
// frames at the animation's native canvas size while bounding GIF quantization
// work to a small, reader-friendly preview.
const LAB_GIF_MAX_WIDTH: u32 = 1024;
const LAB_GIF_MAX_HEIGHT: u32 = 768;
const LAB_GIF_MAX_FRAMES: usize = 24;

struct RenderSignal {
    mutex: Mutex<()>,
    condvar: Condvar,
}

impl RenderSignal {
    fn new() -> Self {
        Self {
            mutex: Mutex::new(()),
            condvar: Condvar::new(),
        }
    }
}

static ACTIVE_RENDER_PATHS: OnceLock<Mutex<HashMap<PathBuf, Arc<RenderSignal>>>> = OnceLock::new();

fn render_signal_is_current(path: &Path, signal: &Arc<RenderSignal>) -> bool {
    ACTIVE_RENDER_PATHS
        .get()
        .and_then(|active| active.lock().ok())
        .and_then(|guard| guard.get(path).cloned())
        .is_some_and(|current| Arc::ptr_eq(&current, signal))
}

#[derive(Debug, Error)]
pub enum DotLottieError {
    #[error("dotLottie I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("dotLottie render error: {0}")]
    Render(String),
    #[error("dotLottie GIF encoding error: {0}")]
    Gif(String),
    #[error("dotLottie ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("dotLottie JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid dotLottie: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotLottieAnimationInfo {
    pub id: String,
    pub name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Source frame rate in thousandths of a frame per second, e.g. 29_970.
    pub fps_milli: u32,
    pub total_frames: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotLottieInfo {
    pub version: String,
    pub initial_animation: String,
    pub animations: Vec<DotLottieAnimationInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DotLottieFrameMetrics {
    pub sha256: String,
    pub non_transparent_pixels: usize,
    pub non_transparent_ratio: f64,
    pub mean_luma: f64,
    pub bbox: Option<DotLottieBoundingBox>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DotLottieBoundingBox {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DotLottieRenderedFrame {
    pub frame: u32,
    pub path: PathBuf,
    pub metrics: DotLottieFrameMetrics,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DotLottieRenderQuality {
    pub rendered_frame_count: usize,
    pub unique_frame_count: usize,
    pub gif_delays: Vec<u16>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DotLottieRenderOutput {
    pub source: PathBuf,
    pub animation_id: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub total_frames: u32,
    pub frames: Vec<DotLottieRenderedFrame>,
    pub gif: Option<PathBuf>,
    pub quality: DotLottieRenderQuality,
}

#[derive(Debug, Deserialize)]
struct Manifest {
    version: String,
    animations: Vec<ManifestAnimation>,
    #[serde(default)]
    initial: Option<Initial>,
}

#[derive(Debug, Deserialize)]
struct Initial {
    animation: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ManifestAnimation {
    id: String,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnimationJson {
    w: u32,
    h: u32,
    fr: f64,
    ip: f64,
    op: f64,
}

fn inspect_archive<R: Read + std::io::Seek>(
    mut archive: ZipArchive<R>,
) -> Result<DotLottieInfo, DotLottieError> {
    if archive.len() > MAX_ENTRIES {
        return Err(DotLottieError::Invalid(format!(
            "archive contains too many entries: {}",
            archive.len()
        )));
    }
    let mut total_uncompressed = 0u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name();
        if name.starts_with('/')
            || name.contains("..")
            || name.bytes().any(|byte| byte == 0 || byte < 0x20)
        {
            return Err(DotLottieError::Invalid(format!(
                "archive contains an unsafe path: {name:?}"
            )));
        }
        let size = entry.size();
        if size > MAX_ENTRY_BYTES {
            return Err(DotLottieError::Invalid(format!(
                "archive entry is too large: {name}"
            )));
        }
        total_uncompressed = total_uncompressed
            .checked_add(size)
            .ok_or_else(|| DotLottieError::Invalid("archive size overflow".into()))?;
        if total_uncompressed > MAX_UNCOMPRESSED_BYTES {
            return Err(DotLottieError::Invalid(
                "archive expands beyond the safety limit".into(),
            ));
        }
    }
    let mut manifest_text = String::new();
    archive
        .by_name("manifest.json")?
        .read_to_string(&mut manifest_text)?;
    let manifest: Manifest = serde_json::from_str(&manifest_text)?;
    if manifest.version != "2" {
        return Err(DotLottieError::Invalid(format!(
            "only dotLottie v2 is supported, found {}",
            manifest.version
        )));
    }
    if manifest.animations.is_empty() {
        return Err(DotLottieError::Invalid(
            "archive contains no animations".into(),
        ));
    }
    let initial = manifest
        .initial
        .and_then(|item| item.animation)
        .filter(|id| manifest.animations.iter().any(|item| &item.id == id))
        .unwrap_or_else(|| manifest.animations[0].id.clone());
    let mut animations = Vec::with_capacity(manifest.animations.len());
    let mut animation_ids = HashSet::with_capacity(manifest.animations.len());
    for item in manifest.animations {
        if item.id.is_empty()
            || item.id.contains('/')
            || item.id.contains('\\')
            || item.id.bytes().any(|byte| byte == 0 || byte < 0x20)
            || !animation_ids.insert(item.id.clone())
        {
            return Err(DotLottieError::Invalid(format!(
                "animation id is empty or duplicated: {:?}",
                item.id
            )));
        }
        let file = format!("a/{}.json", item.id);
        let mut json = String::new();
        archive.by_name(&file)?.read_to_string(&mut json)?;
        let animation: AnimationJson = serde_json::from_str(&json)?;
        let total_frames = animation.op - animation.ip;
        if animation.w == 0
            || animation.h == 0
            || animation.w > MAX_DIMENSION
            || animation.h > MAX_DIMENSION
            || !animation.fr.is_finite()
            || animation.fr <= 0.0
            || animation.fr > MAX_FPS
            || !animation.ip.is_finite()
            || !animation.op.is_finite()
            || total_frames <= 0.0
            || total_frames > MAX_FRAMES
        {
            return Err(DotLottieError::Invalid(format!(
                "animation {} has invalid timing or dimensions",
                item.id
            )));
        }
        animations.push(DotLottieAnimationInfo {
            id: item.id,
            name: item.name,
            width: animation.w,
            height: animation.h,
            fps: animation.fr.round().clamp(1.0, u32::MAX as f64) as u32,
            fps_milli: (animation.fr * 1000.0).round().max(1.0) as u32,
            total_frames: total_frames.ceil() as u32,
        });
    }
    Ok(DotLottieInfo {
        version: manifest.version,
        initial_animation: initial,
        animations,
    })
}

pub fn inspect_dotlottie_bytes(bytes: &[u8]) -> Result<DotLottieInfo, DotLottieError> {
    inspect_archive(ZipArchive::new(Cursor::new(bytes))?)
}

pub fn inspect_dotlottie_path(path: impl AsRef<Path>) -> Result<DotLottieInfo, DotLottieError> {
    inspect_dotlottie_reader(File::open(path)?)
}

pub fn inspect_dotlottie_reader(file: File) -> Result<DotLottieInfo, DotLottieError> {
    inspect_archive(ZipArchive::new(file)?)
}

/// Resolve the optional poster emitted by dotlottie-lab next to the asset.
/// The immutable `.lottie` file remains the source of truth.
pub fn dotlottie_poster_path(path: impl AsRef<Path>) -> Option<PathBuf> {
    let path = path.as_ref();
    let candidates = [
        path.with_extension("poster.png"),
        path.with_file_name(format!(
            "{}.poster.png",
            path.file_stem()?.to_string_lossy()
        )),
    ];
    candidates.into_iter().find(|candidate| {
        candidate
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_PREVIEW_BYTES)
    })
}

/// Resolve the optional animated preview emitted by dotlottie-lab next to the
/// asset. The GIF is a display cache. The `.lottie` archive remains the source
/// of truth and is always validated independently.
pub fn dotlottie_preview_path(path: impl AsRef<Path>) -> Option<PathBuf> {
    let path = path.as_ref();
    let candidate = path.with_extension("preview.gif");
    if !native_cache_ready(path) {
        return None;
    }
    candidate.metadata().ok().and_then(|metadata| {
        (metadata.is_file() && metadata.len() <= MAX_PREVIEW_BYTES).then_some(candidate)
    })
}

/// Resolve raster frames emitted by `dotlottie-lab`. The list is sorted by
/// numeric frame suffix and is intended for a reader-facing player that needs
/// pause and frame stepping. A missing list simply means the caller should use
/// the animated GIF fallback.
pub fn dotlottie_frame_paths(path: impl AsRef<Path>) -> Vec<PathBuf> {
    let path = path.as_ref();
    if !native_cache_ready(path) {
        return Vec::new();
    }
    raw_frame_paths(path)
}

fn render_pixels_to_png(
    path: &Path,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<(), DotLottieError> {
    let file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file.as_file()), width, height);
    encoder
        .add_text_chunk("Software".into(), FRAME_GENERATOR.into())
        .map_err(|error| DotLottieError::Render(error.to_string()))?;
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|error| DotLottieError::Render(error.to_string()))?;
    writer
        .write_image_data(pixels)
        .and_then(|_| writer.finish())
        .map_err(|error| DotLottieError::Render(error.to_string()))?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn frame_metrics(pixels: &[u8], width: u32, height: u32) -> DotLottieFrameMetrics {
    let mut non_transparent_pixels = 0usize;
    let mut sum_luma = 0.0f64;
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = None;
    let mut max_y = None;
    for (index, rgba) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let x = (index as u32) % width.max(1);
        let y = (index as u32) / width.max(1);
        let alpha = rgba[3];
        if alpha > 8 {
            non_transparent_pixels += 1;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = Some(max_x.map_or(x, |current: u32| current.max(x)));
            max_y = Some(max_y.map_or(y, |current: u32| current.max(y)));
        }
        sum_luma += (0.2126 * f64::from(rgba[0])
            + 0.7152 * f64::from(rgba[1])
            + 0.0722 * f64::from(rgba[2]))
            * f64::from(alpha)
            / 255.0;
    }
    let pixels_count = usize::try_from(width.saturating_mul(height)).unwrap_or(usize::MAX);
    let bbox = max_x.zip(max_y).map(|(max_x, max_y)| DotLottieBoundingBox {
        x: min_x,
        y: min_y,
        width: max_x - min_x + 1,
        height: max_y - min_y + 1,
    });
    DotLottieFrameMetrics {
        sha256: format!("{:x}", Sha256::digest(pixels)),
        non_transparent_pixels,
        non_transparent_ratio: if pixels_count == 0 {
            0.0
        } else {
            (non_transparent_pixels as f64 / pixels_count as f64 * 1_000_000.0).round()
                / 1_000_000.0
        },
        mean_luma: if pixels_count == 0 {
            0.0
        } else {
            (sum_luma / pixels_count as f64 * 1_000.0).round() / 1_000.0
        },
        bbox,
    }
}

/// ThorVG owns a process-wide worker pool. Use a bounded pool for native
/// authoring and preview work so large vector frames do not monopolize a
/// single CPU while still avoiding one thread per logical core on laptops.
fn thorvg_worker_count() -> u32 {
    std::thread::available_parallelism()
        // Keep at least two logical CPUs available for GPUI, text shaping and
        // normal editor work. Preview generation is intentionally background
        // work, so using every core would make reading and editing feel less
        // responsive on laptops.
        .map(|count| count.get().saturating_sub(2).clamp(1, 4) as u32)
        .unwrap_or(1)
}

fn downsample_rgba_nearest(
    pixels: &[u8],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
) -> Vec<u8> {
    let mut output = vec![0u8; target_width as usize * target_height as usize * 4];
    for target_y in 0..target_height {
        let source_y = (u64::from(target_y) * u64::from(height) / u64::from(target_height))
            .min(u64::from(height.saturating_sub(1))) as u32;
        for target_x in 0..target_width {
            let source_x = (u64::from(target_x) * u64::from(width) / u64::from(target_width))
                .min(u64::from(width.saturating_sub(1))) as u32;
            let source = ((source_y * width + source_x) * 4) as usize;
            let target = ((target_y * target_width + target_x) * 4) as usize;
            output[target..target + 4].copy_from_slice(&pixels[source..source + 4]);
        }
    }
    output
}

/// Render exact source frames with the same native ThorVG path used by the
/// editor. This is the authoring-lab bridge and deliberately shares no WASM or
/// browser renderer with the validation command.
pub fn render_dotlottie(
    path: impl AsRef<Path>,
    frames: &[u32],
    output_base: impl AsRef<Path>,
    gif_path: Option<&Path>,
) -> Result<DotLottieRenderOutput, DotLottieError> {
    let path = path.as_ref();
    let output_base = output_base.as_ref();
    let info = inspect_dotlottie_path(path)?;
    let animation_info = info
        .animations
        .iter()
        .find(|item| item.id == info.initial_animation)
        .or_else(|| info.animations.first())
        .ok_or_else(|| DotLottieError::Invalid("archive contains no animation".into()))?;
    let frame_count = animation_info.total_frames.max(1);
    let mut selected = frames
        .iter()
        .copied()
        .map(|frame| frame.min(frame_count - 1))
        .collect::<Vec<_>>();
    selected.sort_unstable();
    selected.dedup();
    if selected.is_empty() {
        selected.push(0);
    }
    let bytes = fs::read(path)?;
    let width = animation_info.width;
    let height = animation_info.height;
    let mut player = Player::with_threads(thorvg_worker_count());
    let mut scratch = vec![0u32; width as usize * height as usize];
    player
        .set_sw_target(&mut scratch, width, width, height, ColorSpace::ABGR8888)
        .map_err(|error| DotLottieError::Render(error.to_string()))?;
    player
        .set_viewport(0, 0, width as i32, height as i32)
        .map_err(|error| DotLottieError::Render(error.to_string()))?;
    player
        .load_dotlottie_data(&bytes)
        .map_err(|error| DotLottieError::Render(error.to_string()))?;

    if let Some(parent) = output_base.parent() {
        fs::create_dir_all(parent)?;
    }
    let stem = output_base
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| DotLottieError::Invalid("invalid frame output name".into()))?;
    let mut rendered = Vec::with_capacity(selected.len());
    let delays_for_positions = |positions: &[usize]| {
        positions
            .iter()
            .enumerate()
            .map(|(index, position)| {
                let next_position = positions
                    .get(index + 1)
                    .copied()
                    .unwrap_or_else(|| positions[0]);
                let frame = selected[*position];
                let next = if index + 1 < positions.len() {
                    selected[next_position]
                } else {
                    frame_count + selected[0]
                };
                let span = next.saturating_sub(frame).max(1);
                ((span as f64 * 100.0 / animation_info.fps.max(1) as f64).round() as u16).max(1)
            })
            .collect::<Vec<_>>()
    };
    let all_positions = (0..selected.len()).collect::<Vec<_>>();
    let gif_count = selected.len().min(LAB_GIF_MAX_FRAMES);
    let gif_positions = if gif_count == selected.len() {
        all_positions.clone()
    } else if gif_count <= 1 {
        vec![0]
    } else {
        (0..gif_count)
            .map(|index| index * (selected.len() - 1) / (gif_count - 1))
            .collect::<Vec<_>>()
    };
    let gif_delays = delays_for_positions(&gif_positions);
    let gif_width = ((width as f32)
        * (LAB_GIF_MAX_WIDTH as f32 / width as f32)
            .min(LAB_GIF_MAX_HEIGHT as f32 / height as f32)
            .min(1.0))
    .round()
    .max(1.0) as u32;
    let gif_height = ((height as f32)
        * (LAB_GIF_MAX_WIDTH as f32 / width as f32)
            .min(LAB_GIF_MAX_HEIGHT as f32 / height as f32)
            .min(1.0))
    .round()
    .max(1.0) as u32;
    let mut gif_bytes = Vec::new();
    let mut gif_encoder = gif_path
        .map(|_| {
            gif::Encoder::new(
                &mut gif_bytes,
                u16::try_from(gif_width)
                    .map_err(|_| DotLottieError::Render("GIF width exceeds u16".into()))?,
                u16::try_from(gif_height)
                    .map_err(|_| DotLottieError::Render("GIF height exceeds u16".into()))?,
                &[],
            )
            .map_err(|error| DotLottieError::Gif(error.to_string()))
        })
        .transpose()?;
    if let Some(encoder) = gif_encoder.as_mut() {
        encoder
            .set_repeat(gif::Repeat::Infinite)
            .map_err(|error| DotLottieError::Gif(error.to_string()))?;
    }
    for frame in selected.iter().copied() {
        scratch.fill(0);
        player
            .set_frame((frame as f32).max(0.001))
            .map_err(|error| DotLottieError::Render(error.to_string()))?;
        player
            .render()
            .map_err(|error| DotLottieError::Render(error.to_string()))?;
        let mut pixels = Vec::with_capacity(scratch.len() * 4);
        for pixel in &scratch {
            pixels.extend_from_slice(&pixel.to_le_bytes());
        }
        let frame_path = output_base.with_file_name(format!("{stem}.frame-{frame:05}.png"));
        render_pixels_to_png(&frame_path, width, height, &pixels)?;
        let metrics = frame_metrics(&pixels, width, height);
        rendered.push(DotLottieRenderedFrame {
            frame,
            path: frame_path,
            metrics,
        });
        if let Some(encoder) = gif_encoder.as_mut()
            && let Some(gif_index) = gif_positions
                .iter()
                .position(|position| *position == rendered.len() - 1)
        {
            // Quantizing a full 2600x1890 RGBA frame for every sampled source
            // frame is prohibitively expensive. GIF is only a fallback cache,
            // so encode a bounded, downsampled stream and keep native-size PNG
            // frames for the precise reader/player path.
            let mut gif_pixels =
                downsample_rgba_nearest(&pixels, width, height, gif_width, gif_height);
            let mut encoded = gif::Frame::from_rgba_speed(
                u16::try_from(gif_width)
                    .map_err(|_| DotLottieError::Render("GIF width exceeds u16".into()))?,
                u16::try_from(gif_height)
                    .map_err(|_| DotLottieError::Render("GIF height exceeds u16".into()))?,
                &mut gif_pixels,
                10,
            );
            encoded.delay = gif_delays[gif_index];
            encoder
                .write_frame(&encoded)
                .map_err(|error| DotLottieError::Gif(error.to_string()))?;
        }
    }
    drop(gif_encoder);
    if let Some(gif_path) = gif_path {
        if gif_bytes.len() as u64 > MAX_PREVIEW_BYTES {
            return Err(DotLottieError::Invalid("generated GIF is too large".into()));
        }
        if let Some(parent) = gif_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = gif_path.with_extension("gif.tmp");
        fs::write(&temporary, gif_bytes)?;
        fs::rename(temporary, gif_path)?;
    }
    // A build may change its frame budget between runs. Remove stale sidecars
    // only after the new render has completed successfully, so a failed render
    // never destroys the last usable output.
    remove_stale_frames(output_base, |index| selected.binary_search(&index).is_ok());
    let unique_frame_count = rendered
        .iter()
        .map(|frame| frame.metrics.sha256.as_str())
        .collect::<HashSet<_>>()
        .len();
    Ok(DotLottieRenderOutput {
        source: path.to_path_buf(),
        animation_id: animation_info.id.clone(),
        width,
        height,
        fps: animation_info.fps,
        total_frames: frame_count,
        frames: rendered,
        gif: gif_path.map(Path::to_path_buf),
        quality: DotLottieRenderQuality {
            rendered_frame_count: selected.len(),
            unique_frame_count,
            gif_delays,
        },
    })
}

// Output stems can themselves contain ".frame-". Exact numbering alone is
// insufficient proof of ownership in a shared output directory. Tag new PNGs
// and leave untagged legacy frames (or hand-made replacements) alone.
const FRAME_GENERATOR: &str = "Sanxiu ThorVG frame v1";

fn frame_files(base: &Path) -> Vec<(u32, PathBuf)> {
    let Some(stem) = base.file_name().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let parent = base
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let prefix = format!("{stem}.frame-");
    fs::read_dir(parent)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let digits = name.to_str()?.strip_prefix(&prefix)?.strip_suffix(".png")?;
            if digits.len() != 5 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            (metadata.is_file() && metadata.len() <= MAX_PREVIEW_BYTES)
                .then_some((digits.parse().ok()?, entry.path()))
        })
        .collect()
}

fn generated_frame(path: &Path) -> bool {
    // The tEXt chunk is emitted before the first IDAT. Never decode pixels
    // or read arbitrary-sized files just to identify a stale cache entry.
    let mut header = Vec::new();
    let Ok(mut file) = File::open(path).map(|f| f.take(4096)) else {
        return false;
    };
    if file.read_to_end(&mut header).is_err() {
        return false;
    }
    let mut decoder = png::Decoder::new(Cursor::new(header));
    decoder.set_limits(png::Limits { bytes: 65536 });
    decoder.read_info().is_ok_and(|reader| {
        reader
            .info()
            .uncompressed_latin1_text
            .iter()
            .any(|t| t.keyword == "Software" && t.text == FRAME_GENERATOR)
    })
}

fn remove_stale_frames(base: &Path, keep: impl Fn(u32) -> bool) {
    for (index, path) in frame_files(base) {
        if !keep(index) && generated_frame(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

fn raw_frame_paths(path: &Path) -> Vec<PathBuf> {
    let mut frames = frame_files(&path.with_extension(""));
    frames.sort_by_key(|(index, _)| *index);
    // New previews record their sample count so an unrelated numeric file
    // or an untagged older frame cannot enter playback. Old markers still work.
    if let Some(count) = fs::read_to_string(thorvg_marker_path(path))
        .ok()
        .and_then(|marker| marker.split_once('\n')?.1.parse::<u32>().ok())
    {
        frames.retain(|(index, _)| *index < count);
        if frames.len() as u64 != u64::from(count) {
            return Vec::new();
        }
    }
    frames.into_iter().map(|(_, path)| path).collect()
}

fn thorvg_marker_path(path: &Path) -> PathBuf {
    path.with_extension("preview.thorvg")
}

fn source_digest(path: &Path) -> Result<String, DotLottieError> {
    let bytes = fs::read(path)?;
    Ok(source_digest_bytes(&bytes))
}

fn source_digest_bytes(bytes: &[u8]) -> String {
    format!("{THORVG_CACHE_VERSION}:{:x}", Sha256::digest(bytes))
}

fn native_cache_ready(path: &Path) -> bool {
    let Ok(expected) = source_digest(path) else {
        return false;
    };
    let marker = fs::read_to_string(thorvg_marker_path(path)).ok();
    let preview = path.with_extension("preview.gif");
    marker.as_deref().and_then(|value| value.lines().next()) == Some(expected.as_str())
        && preview.is_file()
        && preview
            .metadata()
            .is_ok_and(|m| m.len() <= MAX_PREVIEW_BYTES)
        && !raw_frame_paths(path).is_empty()
}

/// Render a bounded animated GIF cache from the selected vector animation.
///
/// This is intentionally a background-friendly operation. The `.lottie` ZIP
/// remains the source of truth, while the GIF is a disposable display cache.
/// The renderer replaces its generated sidecars and uses a modest output
/// scale and frame budget so an untrusted archive cannot turn a drag operation
/// into an unbounded allocation.
pub fn ensure_dotlottie_preview(path: impl AsRef<Path>) -> Result<PathBuf, DotLottieError> {
    let path = path.as_ref();
    if native_cache_ready(path) {
        return Ok(path.with_extension("preview.gif"));
    }
    let active = ACTIVE_RENDER_PATHS.get_or_init(|| Mutex::new(HashMap::new()));
    let render_signal = Arc::new(RenderSignal::new());
    let owned_path = path.to_path_buf();
    let existing_signal = {
        let mut active_guard = active
            .lock()
            .map_err(|_| DotLottieError::Render("preview worker lock poisoned".into()))?;
        if let Some(existing_signal) = active_guard.get(path).cloned() {
            Some(existing_signal)
        } else {
            active_guard.insert(owned_path.clone(), render_signal.clone());
            None
        }
    };
    if let Some(existing_signal) = existing_signal {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let mut guard = existing_signal
            .mutex
            .lock()
            .map_err(|_| DotLottieError::Render("preview worker lock poisoned".into()))?;
        while !native_cache_ready(path) {
            // The owner removes the signal and notifies all waiters on both
            // success and failure. If it has already disappeared without a
            // valid cache, fail immediately instead of sleeping until the
            // global 120-second wait deadline.
            if !render_signal_is_current(path, &existing_signal) {
                break;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (next_guard, timeout) = existing_signal
                .condvar
                .wait_timeout(guard, remaining)
                .map_err(|_| DotLottieError::Render("preview worker lock poisoned".into()))?;
            guard = next_guard;
            if timeout.timed_out() {
                break;
            }
        }
        return native_cache_ready(path)
            .then(|| path.with_extension("preview.gif"))
            .ok_or_else(|| DotLottieError::Render("concurrent preview worker failed".into()));
    }
    struct ActiveRenderGuard(PathBuf);
    impl Drop for ActiveRenderGuard {
        fn drop(&mut self) {
            if let Some(active) = ACTIVE_RENDER_PATHS.get()
                && let Ok(mut guard) = active.lock()
                && let Some(signal) = guard.remove(&self.0)
            {
                signal.condvar.notify_all();
            }
        }
    }
    let _active_render = ActiveRenderGuard(owned_path);
    if native_cache_ready(path) {
        return Ok(path.with_extension("preview.gif"));
    }
    let info = inspect_dotlottie_path(path)?;
    let animation_info = info
        .animations
        .iter()
        .find(|item| item.id == info.initial_animation)
        .or_else(|| info.animations.first())
        .ok_or_else(|| DotLottieError::Invalid("archive contains no animation".into()))?;
    let bytes = fs::read(path)?;
    let source_width = animation_info.width.max(1);
    let source_height = animation_info.height.max(1);
    let scale = (PREVIEW_MAX_WIDTH / source_width as f32)
        .min(PREVIEW_MAX_HEIGHT / source_height as f32)
        .min(1.0);
    let target_width = ((source_width as f32 * scale).round() as u32).max(1);
    let target_height = ((source_height as f32 * scale).round() as u32).max(1);
    let frame_count = animation_info.total_frames.max(1) as usize;
    let sample_count = frame_count.min(24);
    // Include both endpoints of the source animation. The previous
    // `frame_count / sample_count` step skipped the final source frame, which
    // made the reader-facing frame counter disagree with the sampled images.
    let sample_denominator = sample_count.saturating_sub(1).max(1) as f32;
    let sample_span = frame_count.saturating_sub(1) as f32;
    let sample_position =
        |index: usize| (index as f32 * sample_span / sample_denominator).max(0.001);
    let mut player = Player::with_threads(thorvg_worker_count());
    let mut scratch = vec![0u32; target_width as usize * target_height as usize];
    player
        .set_sw_target(
            &mut scratch,
            target_width,
            target_width,
            target_height,
            ColorSpace::ABGR8888,
        )
        .map_err(|error| DotLottieError::Render(error.to_string()))?;
    player
        .set_viewport(0, 0, target_width as i32, target_height as i32)
        .map_err(|error| DotLottieError::Render(error.to_string()))?;
    player
        .load_dotlottie_data(&bytes)
        .map_err(|error| DotLottieError::Render(error.to_string()))?;
    let width = u16::try_from(target_width)
        .map_err(|_| DotLottieError::Render("preview width exceeds GIF limit".into()))?;
    let height = u16::try_from(target_height)
        .map_err(|_| DotLottieError::Render("preview height exceeds GIF limit".into()))?;
    let parent = path
        .parent()
        .ok_or_else(|| DotLottieError::Render("dotLottie asset has no parent directory".into()))?;
    let temporary_dir = tempfile::Builder::new()
        .prefix(".dotlottie-thorvg-")
        .tempdir_in(parent)?;
    let mut rendered_frames = 0usize;
    let mut gif_bytes = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut gif_bytes, width, height, &[])
            .map_err(|error| DotLottieError::Gif(error.to_string()))?;
        encoder
            .set_repeat(gif::Repeat::Infinite)
            .map_err(|error| DotLottieError::Gif(error.to_string()))?;
        for index in 0..sample_count {
            // ThorVG treats an exact zero playhead as the pre-load boundary for
            // some Lottie documents. A tiny positive offset renders the visual
            // first frame while keeping the sampling deterministic.
            let source_frame = sample_position(index).min((frame_count.saturating_sub(1)) as f32);
            let next_source_frame = if index + 1 < sample_count {
                sample_position(index + 1).min((frame_count.saturating_sub(1)) as f32)
            } else {
                frame_count as f32 + 0.001
            };
            // GIF delays use hundredths of a second. Preserve the source
            // animation duration instead of replaying a sampled preview too
            // quickly when the frame budget is lower than the source rate.
            let delay = (((next_source_frame - source_frame).max(1.0) * 100.0)
                / animation_info.fps.max(1) as f32)
                .round() as u16;
            let delay = delay.max(1);
            scratch.fill(0);
            player
                .set_frame(source_frame)
                .map_err(|error| DotLottieError::Render(error.to_string()))?;
            player
                .render()
                .map_err(|error| DotLottieError::Render(error.to_string()))?;
            let mut pixels = Vec::with_capacity(scratch.len() * 4);
            for pixel in &scratch {
                // ThorVG's ABGR8888 target is laid out as A-B-G-R in memory on
                // little-endian hosts. PNG expects R-G-B-A byte order.
                pixels.extend_from_slice(&pixel.to_le_bytes()[..]);
            }
            let frame_path = temporary_dir.path().join(format!("frame-{index:05}.png"));
            render_pixels_to_png(&frame_path, target_width, target_height, &pixels)?;
            // Publish the first rendered frame as a poster before the full
            // animation cache is finished. This gives the reader an immediate
            // visual response while the remaining frames are generated in the
            // background. The source archive is content-addressed, so this
            // sidecar cannot become stale for a different animation.
            if index == 0 {
                let poster = path.with_extension("poster.png");
                let poster_tmp = poster.with_extension("poster.png.tmp");
                fs::copy(&frame_path, &poster_tmp)?;
                fs::rename(poster_tmp, poster)?;
            }
            rendered_frames += 1;
            let expected_len = usize::from(width)
                .saturating_mul(usize::from(height))
                .saturating_mul(4);
            if pixels.len() != expected_len {
                return Err(DotLottieError::Render(
                    "renderer returned an unexpected pixel buffer".into(),
                ));
            }
            let mut encoded = gif::Frame::from_rgba_speed(width, height, &mut pixels, 10);
            encoded.delay = delay;
            encoder
                .write_frame(&encoded)
                .map_err(|error| DotLottieError::Gif(error.to_string()))?;
        }
    }
    if gif_bytes.len() as u64 > MAX_PREVIEW_BYTES {
        return Err(DotLottieError::Invalid(
            "generated preview is too large".into(),
        ));
    }
    let output = path.with_extension("preview.gif");
    let temporary = output.with_extension("preview.gif.tmp");
    fs::write(&temporary, gif_bytes)?;
    fs::rename(&temporary, &output)?;
    if let Some(stem) = path.file_stem().and_then(|value| value.to_str()) {
        for index in 0..rendered_frames {
            let frame_path = path.with_file_name(format!("{stem}.frame-{index:05}.png"));
            fs::rename(
                temporary_dir.path().join(format!("frame-{index:05}.png")),
                frame_path,
            )?;
        }
        remove_stale_frames(&path.with_extension(""), |index| {
            (index as usize) < rendered_frames
        });
    }
    fs::write(
        thorvg_marker_path(path),
        format!("{}\n{rendered_frames}", source_digest_bytes(&bytes)),
    )?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_v2_manifest_and_animation_metadata() {
        let mut out = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            zip.write_all(br#"{"version":"2","animations":[{"id":"main","name":"Demo"}],"initial":{"animation":"main"}}"#).unwrap();
            zip.start_file("a/main.json", options).unwrap();
            zip.write_all(br#"{"v":"5.7.0","fr":30,"ip":0,"op":90,"w":640,"h":360,"layers":[]}"#)
                .unwrap();
            zip.finish().unwrap();
        }
        let info = inspect_dotlottie_bytes(&out.into_inner()).unwrap();
        assert_eq!(info.version, "2");
        assert_eq!(info.initial_animation, "main");
        assert_eq!(info.animations[0].total_frames, 90);
        assert_eq!(info.animations[0].width, 640);
    }

    #[test]
    fn rejects_unsafe_archive_paths() {
        let mut out = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("../escape.json", options).unwrap();
            zip.write_all(b"{}").unwrap();
            zip.finish().unwrap();
        }
        let error = inspect_dotlottie_bytes(&out.into_inner()).unwrap_err();
        assert!(error.to_string().contains("unsafe path"));
    }

    #[test]
    fn accepts_a_large_generated_preview_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let asset = dir.path().join("demo.lottie");
        std::fs::write(&asset, b"placeholder").unwrap();
        let preview = dir.path().join("demo.preview.gif");
        let file = File::create(&preview).unwrap();
        file.set_len(17 * 1024 * 1024).unwrap();
        let frame = dir.path().join("demo.frame-00000.png");
        File::create(frame).unwrap();
        fs::write(thorvg_marker_path(&asset), source_digest(&asset).unwrap()).unwrap();
        assert_eq!(dotlottie_preview_path(&asset), Some(preview));
    }

    #[test]
    fn generates_a_bounded_preview_for_a_vector_archive() {
        let dir = tempfile::tempdir().unwrap();
        let asset = dir.path().join("demo.lottie");
        let file = File::create(&asset).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", options).unwrap();
        zip.write_all(
            br#"{"version":"2","animations":[{"id":"main"}],"initial":{"animation":"main"}}"#,
        )
        .unwrap();
        zip.start_file("a/main.json", options).unwrap();
        zip.write_all(br#"{"v":"5.7.0","fr":10,"ip":0,"op":4,"w":32,"h":24,"layers":[]}"#)
            .unwrap();
        zip.finish().unwrap();

        let main = dir.path().join("demo");
        let sibling = dir.path().join("demo.frame-intro");
        render_dotlottie(&asset, &[0], &sibling, None).unwrap();
        let neighbor = dir.path().join("demo.frame-intro.frame-00000.png");
        let original = fs::read(&neighbor).unwrap();
        let unrelated = [
            "demo.frame-intro.poster.png",
            "demo.frame-1.png",
            "demo.frame-00042.png",
        ];
        for name in unrelated {
            fs::write(dir.path().join(name), b"keep").unwrap();
        }
        render_dotlottie(&asset, &[0, 1], &main, None).unwrap();
        let stale = dir.path().join("demo.frame-00001.png");
        assert!(stale.exists());
        assert!(render_dotlottie(&asset, &[0], &main, Some(&asset.join("fail.gif"))).is_err());
        assert!(stale.exists());
        render_dotlottie(&asset, &[0], &main, None).unwrap();
        assert!(!stale.exists());
        let old = dir.path().join("demo.frame-00008.png");
        render_pixels_to_png(&old, 1, 1, &[0; 4]).unwrap();
        let preview = ensure_dotlottie_preview(&asset).unwrap();
        assert!(!old.exists());
        assert_eq!(dotlottie_frame_paths(&asset).len(), 4);
        assert_eq!(fs::read(&neighbor).unwrap(), original);
        for name in unrelated {
            assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"keep");
        }
        assert_eq!(
            preview.extension().and_then(|ext| ext.to_str()),
            Some("gif")
        );
        assert!(std::fs::read(&preview).unwrap().starts_with(b"GIF89a"));
        assert!(dotlottie_poster_path(&asset).is_some());
    }

    #[test]
    fn concurrent_preview_requests_share_one_render_result() {
        let dir = tempfile::tempdir().unwrap();
        let asset = dir.path().join("concurrent.lottie");
        let file = File::create(&asset).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", options).unwrap();
        zip.write_all(
            br#"{"version":"2","animations":[{"id":"main"}],"initial":{"animation":"main"}}"#,
        )
        .unwrap();
        zip.start_file("a/main.json", options).unwrap();
        zip.write_all(br#"{"v":"5.7.0","fr":10,"ip":0,"op":4,"w":32,"h":24,"layers":[]}"#)
            .unwrap();
        zip.finish().unwrap();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let first_asset = asset.clone();
        let first_barrier = barrier.clone();
        let first = std::thread::spawn(move || {
            first_barrier.wait();
            ensure_dotlottie_preview(first_asset).unwrap()
        });
        let second_asset = asset.clone();
        let second_barrier = barrier.clone();
        let second = std::thread::spawn(move || {
            second_barrier.wait();
            ensure_dotlottie_preview(second_asset).unwrap()
        });
        barrier.wait();
        let first_preview = first.join().unwrap();
        let second_preview = second.join().unwrap();
        assert_eq!(first_preview, second_preview);
        assert!(native_cache_ready(&asset));
    }
}
