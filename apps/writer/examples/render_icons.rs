//! Regenerate the desktop PNG fallbacks with `cargo run -p writer --example render_icons`.
#[path = "../src/icon.rs"]
mod icon;

fn main() -> image::ImageResult<()> {
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    for (side, file) in [
        (128, "sanxiu-128.png"),
        (512, "sanxiu-512.png"),
        (1024, "sanxiu.png"),
    ] {
        icon::rasterize(side).save(assets.join(file))?;
    }
    Ok(())
}
