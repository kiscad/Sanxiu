#!/usr/bin/env python3
"""Record Writer on a private Xvfb, replay VP8 frames and verify SQLite.
Use the same CLI as x11.py. Requires GStreamer with ximagesrc and VP8/WebM.
"""

import signal
from pathlib import Path
from time import monotonic, sleep

from PIL import Image, ImageChops, ImageStat
from x11 import Case, digest, main, process, require


class Recording(Case):
    output_video = None

    def start_recorder(self):
        # Use x11.py's dedicated, live Xvfb *and* a single Writer window.
        # Never query the inherited environment for a display or a window.
        display = self.env["DISPLAY"]
        require(
            self.server.poll() is None
            and display.startswith(":")
            and display[1:].isdecimal(),
            "Private Xvfb required",
        )
        require(self.window.isdecimal() and int(self.window) > 0, "Writer XID required")
        require(self.geometry()[2:] == (1360, 840), "Unexpected Writer window size")
        x, y, width, height = self.geometry()
        require(
            x >= 0 and y >= 0 and x + width <= 1600 and y + height <= 1000,
            "Writer must be visible",
        )
        return process(
            [
                "gst-launch-1.0",
                "-e",
                "-q",
                "ximagesrc",
                f"display-name={display}",
                f"startx={x}",
                f"starty={y}",
                f"endx={x + width - 1}",
                f"endy={y + height - 1}",
                "use-damage=false",
                "show-pointer=false",
                "!",
                "video/x-raw,framerate=15/1",
                "!",
                "videoconvert",
                "!",
                "video/x-raw,format=I420",
                "!",
                "vp8enc",
                "deadline=1",
                "threads=4",
                "target-bitrate=2000000",
                "keyframe-max-dist=24",
                "!",
                "webmmux",
                "!",
                "filesink",
                "location=writing.webm",
            ],
            self.env,
            self.root,
        )

    def validate(self, references):
        # Decode the recording without any video display. Checkpoint screenshots
        # must be present in order; a black stream, wrong desktop, or frozen
        # first frame won't pass. Decode only four samples/second to temporary PNGs.
        self.run(
            "gst-launch-1.0",
            "-q",
            "filesrc",
            "location=writing.webm",
            "!",
            "matroskademux",
            "!",
            "vp8dec",
            "!",
            "videorate",
            "!",
            "video/x-raw,framerate=4/1",
            "!",
            "videoconvert",
            "!",
            "video/x-raw,format=RGB",
            "!",
            "pngenc",
            "!",
            "multifilesink",
            "location=sample-%03d.png",
            timeout=20,
        )
        files = sorted(self.root.glob("sample-*.png"))
        require(16 <= len(files) <= 60, "Expected 4–15 seconds of video")
        images = []
        for f in files:
            with Image.open(f) as decoded:
                require(
                    decoded.size == (1360, 840), "Video dimensions do not match Writer"
                )
                images.append(decoded.resize((680, 420)).convert("L"))
        pos = 0
        for label, shot in references:
            # VP8 encodes limited-range luma. Ignore up to six levels of
            # uniform conversion error before measuring matching detail.
            image = shot.resize((680, 420)).convert("L")
            errors = [
                ImageStat.Stat(
                    ImageChops.difference(frame, image).point(
                        lambda value: max(0, value - 6)
                    )
                ).mean[0]
                for frame in images[pos:]
            ]
            require(errors and min(errors) < 0.8, f"Missing recorded frame for {label}")
            pos += errors.index(min(errors))
            self.record["checks"].append(
                {
                    "step": label,
                    "video_frame_at_4fps": pos,
                    "excess_luma_mae": round(min(errors), 3),
                    "ok": True,
                }
            )
            pos += 1
        output = self.output / "writing.webm"
        output.write_bytes((self.root / "writing.webm").read_bytes())
        Recording.output_video = output
        self.record["video"] = {
            "file": output.name,
            "sha256": digest(output.read_bytes()),
            "codec": "VP8",
            "fps": 15,
            "window": [1360, 840],
            "decoded_frames_at_4fps": len(files),
        }

    def writing(self):
        self.record["recorder_sha256"] = digest(Path(__file__).read_bytes())
        first = "# 潮汐日记\n潮水退去，岸边的石阶露出水面。"
        second = "# River crossing\n清晨的渡船穿过薄雾。\n\nWe took the old road along the river.\nThe road ended at the water.\n\n"
        typed = "The road is clear."
        edited = second + typed
        self.seed(first, second)
        references = []
        with self.open():
            self.key("F10", "Up", "Up", "Up", "Return")
            sleep(0.4)
            with self.start_recorder() as recorder:
                begin = monotonic()

                def mark(name):
                    require(recorder.poll() is None, "Recorder exited early")
                    sleep(0.24)
                    references.append((name, self.shot(name)))
                    sleep(0.32)

                sleep(0.42)
                self.key("ctrl+o")
                sleep(0.18)
                self.type_text("river")
                mark("quick-open")
                self.key("Return", "ctrl+End")
                sleep(0.5)
                self.key("ctrl+period")
                sleep(0.4)
                self.type_text(typed)
                self.expect("typed", [first, edited])
                mark("writing-mode")
                self.key("Escape", "ctrl+h")
                sleep(0.18)
                self.type_text("road")
                self.key("Return", "Tab")
                self.type_text("path")
                mark("preview")
                self.key("ctrl+Return")
                self.expect("replace", [first, edited.replace("road", "path")])
                mark("replaced")
                self.key("Escape", "ctrl+z")
                self.expect("undo", [first, edited])
                mark("restored")
                require(monotonic() - begin < 15, "Video exceeded the time budget")
                recorder.send_signal(signal.SIGINT)
                require(recorder.wait(timeout=6) == 0, "Could not finalize the WebM")
        with self.open():
            self.expect("reopen", [first, edited])
        self.validate(references)


if __name__ == "__main__":
    status = main(Recording, ("writing",))
    if status == 0 and (video := Recording.output_video):
        with (video.parent / "SHA256SUMS").open("a") as hashes:
            hashes.write(f"{digest(video.read_bytes())}  {video.name}\n")
    raise SystemExit(status)
