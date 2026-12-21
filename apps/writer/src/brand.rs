//! The desktop identity is independent of the CLI, vault paths and link scheme.
use gpui_kit::{App, Global, Img, RenderImage, Window, img, prelude::*, px};
use std::{collections::HashMap, sync::Arc};

#[path = "icon.rs"]
mod icon;

pub fn app_id() -> &'static str {
    if writer_store::profile::Profile::current().is_dev() {
        "io.github.kiscad.Sanxiu.Dev"
    } else {
        "io.github.kiscad.Sanxiu"
    }
}

pub fn window_name(chinese: bool) -> &'static str {
    match (writer_store::profile::Profile::current().is_dev(), chinese) {
        (true, true) => "散修 Sanxiu · 开发版",
        (true, false) => "Sanxiu · Dev",
        (false, true) => BILINGUAL_NAME,
        (false, false) => NAME,
    }
}
pub const NAME: &str = "Sanxiu";
pub const NAME_ZH: &str = "散修";
pub const BILINGUAL_NAME: &str = "散修 Sanxiu";

/// Linux window metadata takes RGBA, not a vector or a GPUI texture.
pub fn window_icon() -> Arc<image::RgbaImage> {
    Arc::new(icon::rasterize(128))
}

#[derive(Default)]
struct Logos(HashMap<u32, Arc<RenderImage>>);

impl Global for Logos {}

pub fn logo(size: f32, window: &Window, cx: &mut App) -> Img {
    // Render once per physical size. Sampling a large source texture at 26px
    // skips thin details, especially at fractional desktop scale factors.
    let side = (size * window.scale_factor()).round().clamp(1., 256.) as u32;
    let logo = cx
        .default_global::<Logos>()
        .0
        .entry(side)
        .or_insert_with(|| {
            let mut pixels = icon::rasterize(side);
            for pixel in pixels.pixels_mut() {
                pixel.0.swap(0, 2); // GPUI textures use BGRA.
            }
            Arc::new(RenderImage::new([image::Frame::new(pixels)]))
        });
    img(logo.clone()).size(px(size)).flex_shrink_0()
}
