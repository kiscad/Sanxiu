use super::{DotLottieError, inspect_dotlottie_bytes, thorvg_worker_count};
use dotlottie_rs::{ColorSpace, Player};

/// A single, seekable editor animation. Keep it on its owning render thread
/// and send only the returned pixels to the UI.
pub struct MemoryPlayer {
    // ThorVG retains the address passed to set_sw_target. The target is never
    // resized and fields drop in declaration order, so it outlives the player.
    player: Player,
    target: Vec<u32>,
    size: (u32, u32),
}

impl MemoryPlayer {
    /// Validate the archive and fit its initial animation inside the given box.
    pub fn new(bytes: &[u8], max_width: u32, max_height: u32) -> Result<Self, DotLottieError> {
        if max_width == 0 || max_height == 0 {
            return Err(DotLottieError::Invalid("empty render target".into()));
        }
        let info = inspect_dotlottie_bytes(bytes)?;
        let animation = info
            .animations
            .iter()
            .find(|item| item.id == info.initial_animation)
            .ok_or_else(|| DotLottieError::Invalid("missing initial animation".into()))?;
        let scale = (max_width as f64 / animation.width as f64)
            .min(max_height as f64 / animation.height as f64)
            .min(1.0);
        let width = (animation.width as f64 * scale).round().max(1.0) as u32;
        let height = (animation.height as f64 * scale).round().max(1.0) as u32;
        let mut renderer = Self {
            player: Player::with_threads(thorvg_worker_count()),
            target: vec![0; width as usize * height as usize],
            size: (width, height),
        };
        renderer
            .player
            .set_sw_target(
                &mut renderer.target,
                width,
                width,
                height,
                ColorSpace::ARGB8888S,
            )
            .and_then(|()| {
                renderer
                    .player
                    .set_viewport(0, 0, width as i32, height as i32)
            })
            .and_then(|()| renderer.player.load_dotlottie_data(bytes))
            .map_err(|error| DotLottieError::Render(error.to_string()))?;
        // The runtime can report a load failure via a player event even if
        // load_dotlottie_data itself returned Ok.
        if renderer.player.animation_id().map(|id| id.to_bytes()) != Some(animation.id.as_bytes()) {
            return Err(DotLottieError::Render(
                "initial animation failed to load".into(),
            ));
        }
        Ok(renderer)
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Fetch a zero-based source frame as tightly packed, straight-alpha BGRA.
    /// Requests beyond the end select the last available frame.
    pub fn render_bgra(&mut self, frame: u32) -> Result<Vec<u8>, DotLottieError> {
        let position = (frame as f32).min((self.player.total_frames() - 1.0).max(0.0));
        // Loading already paints frame zero. ThorVG rejects a seek to the
        // current frame, including the only frame of a still animation.
        if self.player.current_frame() != position {
            self.player
                .set_frame(position)
                .and_then(|()| self.player.render())
                .map_err(|error| DotLottieError::Render(error.to_string()))?;
        }
        // ARGB8888S stores a straight-alpha 0xAARRGGBB word per pixel.
        let mut bgra = Vec::with_capacity(self.target.len() * 4);
        for pixel in &self.target {
            bgra.extend_from_slice(&pixel.to_le_bytes());
        }
        Ok(bgra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Cursor, Write};

    // The second animation has a half-opacity red solid on its first frame.
    fn archive(frames: u32) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, data) in [
            (
                "manifest.json",
                json!({
                    "version": "2", "animations": [{"id": "other"}, {"id": "main"}],
                    "initial": {"animation": "main"}
                }),
            ),
            (
                "a/other.json",
                json!({
                    "v":"5.7.0", "fr":24, "ip":0, "op":4, "w":64, "h":64, "layers":[]
                }),
            ),
            (
                "a/main.json",
                json!({
                    "v":"5.7.0", "fr":29.97, "ip":0, "op":frames, "w":32, "h":16,
                    "layers":[{"ty":1, "ind":1, "sw":32, "sh":16, "sc":"#ff0000",
                        "ip":0, "op":1, "st":0, "ks":{
                            "o":{"a":0,"k":50}, "r":{"a":0,"k":0},
                            "p":{"a":0,"k":[0,0,0]}, "a":{"a":0,"k":[0,0,0]},
                            "s":{"a":0,"k":[100,100,100]}
                        }
                    }]
                }),
            ),
        ] {
            zip.start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.to_string().as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn seeks_initial_animation_and_returns_straight_alpha_bgra() {
        let bytes = archive(3);
        let info = inspect_dotlottie_bytes(&bytes).unwrap();
        assert_eq!(info.animations[1].fps_milli, 29_970);
        let mut player = MemoryPlayer::new(&bytes, 17, 8).unwrap();
        drop(bytes);
        assert_eq!(player.size(), (16, 8));
        let first = player.render_bgra(0).unwrap();
        assert_eq!(first.len(), 16 * 8 * 4);
        let center = (4 * 16 + 8) * 4;
        let pixel = &first[center..center + 4];
        assert!(matches!(pixel, [0, 0, 254..=255, 127..=128]), "{pixel:?}");
        assert_eq!(player.render_bgra(0).unwrap(), first);
        let last = player.render_bgra(2).unwrap();
        assert_eq!(last[center + 3], 0);
        assert_eq!(player.render_bgra(u32::MAX).unwrap(), last);
        assert_eq!(player.render_bgra(0).unwrap(), first);
    }

    #[test]
    fn single_frame_can_be_read_repeatedly() {
        let mut player = MemoryPlayer::new(&archive(1), 1024, 768).unwrap();
        assert_eq!(player.size(), (32, 16));
        let first = player.render_bgra(0).unwrap();
        assert!(first.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0));
        assert_eq!(player.render_bgra(1).unwrap(), first);
    }

    #[test]
    fn rejects_invalid_input_and_empty_targets() {
        assert!(MemoryPlayer::new(b"invalid", 100, 100).is_err());
        assert!(MemoryPlayer::new(&archive(1), 0, 100).is_err());
    }
}
