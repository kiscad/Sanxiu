//! Raster fallbacks for desktop APIs that cannot consume the scalable icon.
use image::{RgbaImage, imageops};
use resvg::{tiny_skia, usvg};

const SVG: &[u8] = include_bytes!("../assets/sanxiu.svg");

pub fn rasterize(side: u32) -> RgbaImage {
    let tree = usvg::Tree::from_data(SVG, &usvg::Options::default()).expect("embedded Sanxiu SVG");
    let high = side * if side <= 128 { 4 } else { 2 };
    let scale = high as f32 / tree.size().width();
    let mut surface = tiny_skia::Pixmap::new(high, high).expect("icon surface");
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut surface.as_mut(),
    );
    // Downsample premultiplied colors to avoid dark fringes on transparent
    // edges. Convert to straight alpha only once at the output size.
    let source = RgbaImage::from_raw(high, high, surface.take()).expect("RGBA icon");
    let mut icon = imageops::resize(&source, side, side, imageops::FilterType::Triangle);
    for pixel in icon.pixels_mut() {
        let a = u32::from(pixel[3]);
        if a != 0 && a != 255 {
            for v in &mut pixel.0[..3] {
                *v = ((u32::from(*v) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    icon
}

#[cfg(test)]
mod tests {
    #[test]
    fn bottle_is_antialiased_on_transparent_background_at_desktop_sizes() {
        for side in [16, 26, 33, 36, 52, 128] {
            let image = super::rasterize(side);
            assert_eq!(image.dimensions(), (side, side));
            let mut soft = 0;
            let mut jade = 0;
            for (x, y, p) in image.enumerate_pixels() {
                if x == 0 || y == 0 || x == side - 1 || y == side - 1 {
                    assert!(p[3] < 240, "clipped icon at {side}px");
                }
                soft += u32::from((12..242).contains(&p[3]));
                jade += u32::from(p[3] == 255 && p[1] > p[0] && p[1] > p[2]);
            }
            assert!(
                soft > side && jade > side * side / 6,
                "incorrect icon at {side}px"
            );
        }
    }
}
