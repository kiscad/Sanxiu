//! The desktop identity is independent of the CLI, vault paths and link scheme.
use gpui_kit::{Image, ImageFormat, Img, img, prelude::*, px};
use std::sync::{Arc, LazyLock};

pub const APP_ID: &str = "io.github.kiscad.Sanxiu";
pub const NAME: &str = "Sanxiu";
pub const NAME_ZH: &str = "散修";
pub const BILINGUAL_NAME: &str = "散修 Sanxiu";

const ICON: &[u8] = include_bytes!("../assets/sanxiu-128.png");

pub fn window_icon() -> Arc<image::RgbaImage> {
    Arc::new(
        image::load_from_memory(ICON)
            .expect("embedded Sanxiu icon")
            .into_rgba8(),
    )
}

pub fn logo(size: f32) -> Img {
    static LOGO: LazyLock<Arc<Image>> =
        LazyLock::new(|| Arc::new(Image::from_bytes(ImageFormat::Png, ICON.to_vec())));
    img(LOGO.clone()).size(px(size)).flex_shrink_0()
}
