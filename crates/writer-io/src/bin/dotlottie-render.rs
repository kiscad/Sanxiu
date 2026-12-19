use serde_json::json;
use std::env;
use std::path::PathBuf;
use writer_io::dotlottie::render_dotlottie;

fn main() {
    let args = env::args().skip(1).collect::<Vec<_>>();
    if args.len() < 3 || args.len() > 4 {
        eprintln!(
            "usage: dotlottie-render <input.lottie> <output-base> <frame,frame,...> [gif-path]"
        );
        std::process::exit(2);
    }
    let frames = args[2]
        .split(',')
        .filter(|value| !value.is_empty())
        .map(|value| value.parse::<u32>())
        .collect::<Result<Vec<_>, _>>()
        .unwrap_or_else(|_| {
            eprintln!("frame list must contain unsigned integers");
            std::process::exit(2);
        });
    let gif = args.get(3).map(PathBuf::from);
    let report = render_dotlottie(
        PathBuf::from(&args[0]),
        &frames,
        PathBuf::from(&args[1]),
        gif.as_deref(),
    )
    .unwrap_or_else(|error| {
        eprintln!("dotLottie ThorVG render failed: {error}");
        std::process::exit(1);
    });
    let unique_count = report
        .frames
        .iter()
        .map(|frame| frame.metrics.sha256.as_str())
        .collect::<std::collections::HashSet<_>>()
        .len();
    let frames = report
        .frames
        .iter()
        .map(|frame| json!({"frame": frame.frame, "path": frame.path, "metrics": frame.metrics}))
        .collect::<Vec<_>>();
    println!("{}", serde_json::to_string(&json!({
        "source": report.source,
        "animationId": report.animation_id,
        "width": report.width,
        "height": report.height,
        "fps": report.fps,
        "totalFrames": report.total_frames,
        "frames": frames,
        "gif": report.gif,
        "quality": { "renderedFrameCount": report.quality.rendered_frame_count, "uniqueFrameCount": unique_count, "gifDelays": report.quality.gif_delays },
    })).expect("render report must serialize"));
}
