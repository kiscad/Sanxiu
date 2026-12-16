#!/usr/bin/env python3
"""R3-25 X11 black-box probe. Requires a release binary, Xvfb, libXtst, xdotool, Pillow.
No default display, vault or home is accessed. See scale.md for sample definitions.
"""

import argparse
import csv
import ctypes as ct
import hashlib
import json
import math
import os
import shutil
import sqlite3
import subprocess as sp
import tempfile
from collections import Counter
from pathlib import Path
from time import monotonic_ns as now
from time import sleep

from PIL import Image, ImageChops

CLOCK = 1_000_000
X = ct.CDLL("libX11.so.6")
XT = ct.CDLL("libXtst.so.6")
P, ULONG, INT = ct.c_void_p, ct.c_ulong, ct.c_int


def api(lib, func, result, *arguments):
    call = getattr(lib, func)
    call.argtypes = arguments
    call.restype = result
    return call


open_display = api(X, "XOpenDisplay", P, ct.c_char_p)
get_root = api(X, "XDefaultRootWindow", ULONG, P)
get_image = api(X, "XGetImage", P, P, ULONG, INT, INT, INT, INT, ULONG, INT)
destroy_image = api(X, "XDestroyImage", INT, P)
focus = api(X, "XSetInputFocus", INT, P, ULONG, INT, ULONG)
sync = api(X, "XSync", INT, P, INT)
close = api(X, "XCloseDisplay", INT, P)
symbol = api(X, "XStringToKeysym", ULONG, ct.c_char_p)
keycode = api(X, "XKeysymToKeycode", ct.c_ubyte, P, ULONG)
fake_key = api(XT, "XTestFakeKeyEvent", INT, P, INT, INT, ULONG)


class XImage(ct.Structure):
    _fields_ = [(name, INT) for name in ["width", "height", "xoffset", "format"]] + [
        ("data", P)
    ]


class Display:
    def __init__(self, display):
        self.d = open_display(display.encode())
        assert self.d
        self.root = get_root(self.d)

    def grab(self, rect=(0, 0, 1440, 900)):
        x, y, w, h = rect
        ptr = get_image(self.d, self.root, x, y, w, h, 0xFFFFFFFF, 2)
        assert ptr
        try:
            data = ct.string_at(XImage.from_address(ptr).data, w * h * 4)
        finally:
            destroy_image(ptr)
        return Image.frombytes("RGB", (w, h), data, "raw", "BGRX")

    def press(self, *keys):
        codes = [keycode(self.d, symbol(k.encode())) for k in keys]
        assert all(codes), keys
        for c in codes:
            fake_key(self.d, c, 1, 0)
        for c in reversed(codes):
            fake_key(self.d, c, 0, 0)
        sync(self.d, 0)


def seed(exe, env):
    sp.run([exe, "list-sheets"], env=env, check=True, stdout=sp.DEVNULL)
    path = Path(env["WRITER_DATA_DIR"]) / "library.sqlite"
    assert path.exists()
    db = sqlite3.connect(path, timeout=5)
    with db:
        for i in range(10000):
            sid = f"s-{i:05}"
            body = "风起时，河岸边有人等过路的船。\nThe river flows.\n" * 16
            title = f"草稿 {i:05}"
            text = f"# {title}\n\n{body}"
            assert len(text.encode()) == 1024
            checksum = hashlib.sha256(text.encode() + b"\0[]").hexdigest()
            db.execute(
                "INSERT INTO sheets(id,group_id,manual_order,created_at,updated_at) VALUES(?,?,?,?,?)",
                (sid, "inbox", i, i + 1, i + 1),
            )
            db.execute(
                "INSERT INTO checkpoints(sheet_id,rev,source,objects_json,checksum) VALUES(?,0,?,'[]',?)",
                (sid, text, checksum),
            )
            db.execute(
                "INSERT INTO sheet_index VALUES(?,0,?,?,?,?)",
                (sid, title, body[:75], title.lower(), text.lower()),
            )
    db.close()
    return path


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait()


def run(args, tmp):
    tmp = Path(tmp)
    exe = Path(args.writer).resolve(strict=True)
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("WRITER_", "XDG_", "WAYLAND_"))
        and k not in {"DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS"}
    }
    for key in (
        "HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "WRITER_DATA_DIR",
    ):
        path = tmp / key
        path.mkdir(mode=0o700)
        env[key] = str(path)
    env.update(
        XDG_SESSION_TYPE="x11",
        GDK_BACKEND="x11",
        RUST_LOG="info",
        RUST_FONTCONFIG_DLOPEN="1",
    )
    if args.icd:
        env["VK_DRIVER_FILES"] = args.icd
    db_path = seed(exe, env)
    r, w = os.pipe()
    server = sp.Popen(
        [
            args.xvfb,
            "-displayfd",
            str(w),
            "-screen",
            "0",
            "1440x900x24",
            "-nolisten",
            "tcp",
            "-noreset",
        ],
        pass_fds=(w,),
        env=env,
    )
    os.close(w)
    client = None
    try:
        with os.fdopen(r) as f:
            display = f.readline().strip()
        assert display.isdecimal()
        env["DISPLAY"] = ":" + display
        print("Dedicated Xvfb", env["DISPLAY"], flush=True)
        client = Display(env["DISPLAY"])
        with (args.output / "application.log").open("w") as log:
            args.marker = None
            if args.frame_metrics:
                args.marker = os.memfd_create("writer-frames")
                env["WRITER_FRAME_METRICS_FD"] = str(args.marker)
            start = now()
            proc = sp.Popen(
                [exe],
                env=env,
                stdout=log,
                stderr=log,
                pass_fds=() if args.marker is None else (args.marker,),
            )
            try:
                windows = sp.check_output(
                    [
                        "xdotool",
                        "search",
                        "--sync",
                        "--onlyvisible",
                        "--pid",
                        str(proc.pid),
                    ],
                    env=env,
                    timeout=30,
                ).splitlines()
                focus(client.d, int(windows[-1]), 2, 0)
                sync(client.d, 0)
                measure(client, proc, start, db_path, args)
            finally:
                stop(proc)
                if args.marker is not None:
                    os.close(args.marker)
    finally:
        if client:
            close(client.d)
        stop(server)


def main_cpu(pid):
    # The thread-group leader runs GPUI on Linux. This is on-CPU time from
    # the kernel scheduler, not a frame duration or a sum of worker times.
    return int(Path(f"/proc/{pid}/schedstat").read_text().split()[0])


def process_stats(pid):
    status = Path(f"/proc/{pid}/status").read_text().splitlines()
    io = Path(f"/proc/{pid}/io").read_text().splitlines()
    return {
        r.split(":")[0]: int(r.split()[1])
        for r in status + io
        if r.split(":")[0] in {"VmRSS", "VmHWM", "rchar", "syscr", "wchar", "syscw"}
    }


def summary(values):
    values = sorted(values)
    return {
        f"p{p}": round(values[math.ceil(len(values) * p / 100) - 1], 3)
        for p in (50, 95, 99, 100)
    }


def frame_boundary(args, stage):
    if args.marker is not None:
        os.pwrite(args.marker, bytes([stage]), 0)


def read_frames(output, metrics):
    # Each GPUI measurement appears once in an HDR bucket. Subtracting
    # cumulative bucket counts excludes startup and separates the phases.
    records = {}
    reads = {}
    for line in (output / "application.log").read_text(errors="replace").splitlines():
        if line.startswith("WRITER_READ_METRICS "):
            _, stage, *fields = line.split()
            reads[int(stage)] = {
                k: int(v) for k, v in (field.split("=", 1) for field in fields)
            }
        if not line.startswith("WRITER_FRAME_METRICS "):
            continue
        _, stage, missing, *entries = line.split()
        counts = Counter()
        for entry in entries:
            name, end_ns, n = entry.split(":")
            counts[name, int(end_ns)] += int(n)
        records[int(stage)] = (int(missing), counts)
    if records.keys() != {1, 2, 3} or reads.keys() != records.keys():
        raise RuntimeError(
            "Missing GPUI samples. Build Writer with --features frame-metrics "
            "and use a Linux system with /proc and memfd."
        )
    with (output / "frames.csv").open("w", newline="") as file:
        writer = csv.writer(file, lineterminator="\n")
        writer.writerow(("phase", "metric", "bucket_ns", "frames"))
        for i, phase in enumerate(("input", "query"), 1):
            metrics[phase]["repository_reads"] = {
                k: v - reads[i][k] for k, v in reads[i + 1].items()
            }
            before, previous = records[i]
            after, current = records[i + 1]
            if not current >= previous or after < before:
                raise ValueError("GPUI counters reset during sampling")
            frames = {"no_frame_signal": after - before}
            metrics[phase]["gpui_frames"] = frames
            delta = current - previous
            for name in ("draw", "work", "input"):
                values = []
                for (metric, ns), n in sorted(delta.items()):
                    if metric == name:
                        writer.writerow((phase, name, ns, n))
                        values.extend([ns / CLOCK] * n)
                frames[name] = {
                    "count": len(values),
                    "over_8_ms": sum(v > 8 for v in values),
                    "ms": summary(values) if values else None,
                }


def wait_pixels(x, rect, predicate, proc):
    deadline = now() + 5_000 * CLOCK
    while now() <= deadline and proc.poll() is None:
        image = x.grab(rect)
        if predicate(image):
            return image
        sleep(0.0006)
    x.grab().save(args.output / "timeout.png")
    raise TimeoutError(f"timed out waiting for {rect}, writer returned {proc.poll()}")


def teal(image):
    return sum(
        n
        for n, (r, g, b) in image.getcolors(maxcolors=100000)
        if g > r + 50 and b > r + 40 and 80 < g < 135
    )


def measure(x, proc, start, db_path, args):
    # Fixed Xvfb resolution and default light theme. Require a non-empty
    # heading, not just a white window, before considering startup complete.
    wait_pixels(
        x,
        (622, 128, 198, 38),
        lambda im: (
            sum(im.convert("L").histogram()[245:]) > 3000
            and sum(im.convert("L").histogram()[:90]) > 80
        ),
        proc,
    )
    metrics = {
        "first_heading_ms": round((now() - start) / CLOCK, 3),
        "start": process_stats(proc.pid),
        "cpu": next(
            line.split(": ")[1]
            for line in Path("/proc/cpuinfo").read_text().splitlines()
            if line.startswith("model name")
        ),
        "kernel": os.uname().release,
        "display": "Xvfb 1440x900x24",
        "sheets": 10000,
        "bytes_per_sheet": 1024,
        "protocol": "X11/XTest",
        "writer_sha256": hashlib.sha256(
            Path(f"/proc/{proc.pid}/exe").read_bytes()
        ).hexdigest(),
    }
    x.grab().save(args.output / "start.png")
    x.press("Control_L", "Home")
    x.press("Down")
    x.press("Home")
    sleep(0.2)
    samples = []

    def event(phase, index, key, rect, done):
        cpu = main_cpu(proc.pid)
        begin = now()
        x.press(key)
        shot = wait_pixels(x, rect, done, proc)
        elapsed = (now() - begin) / CLOCK
        work = (main_cpu(proc.pid) - cpu) / CLOCK
        samples.append((phase, index, key, round(elapsed, 3), round(work, 3)))
        return shot

    def changed(im, prev):
        return sum(ImageChops.difference(im, prev).convert("L").histogram()[45:]) > 7

    def type_row(phase, count):
        # Enter 50 literal characters per row. Observe the text area and
        # cursor only. Toolbar, scrollbar, status and sidebars are excluded.
        rect = (620, 165, 635, 660)
        last = x.grab(rect)
        for i in range(count):
            key = "Return" if i % 51 == 50 else ("x" if i % 2 == 0 else "y")
            last = event(phase, i, key, rect, lambda im, last=last: changed(im, last))
            if i % 250 == 249:
                print(phase, i + 1, flush=True)
        sleep(0.25)
        x.grab().save(args.output / f"{phase}.png")
        metrics[phase] = process_stats(proc.pid)
        with sqlite3.connect(db_path) as db:
            result = db.execute(
                "SELECT s.id,s.head_rev,c.source FROM sheets s JOIN checkpoints c ON c.sheet_id=s.id AND c.rev=s.checkpoint_rev WHERE s.head_rev>0"
            ).fetchall()
            assert (
                len(result) == 1 and result[0][0] == "s-00000" and result[0][1] == count
            ), result
            text = result[0][2]
            expected = "".join(
                "\n" if i % 51 == 50 else ("x" if i % 2 == 0 else "y")
                for i in range(count)
            )
            assert text.startswith("# 草稿 00000\n" + expected + "\n风起时"), (
                phase,
                result[0][1],
                text[:150],
            )
            metrics[phase]["head_revision"] = result[0][1]
            metrics[phase]["committed_inputs"] = count

    def search(phase, n):
        x.press("Control_L", "o")
        rect = (440, 175, 167, 36)
        ready = lambda im: teal(im) > 4000
        prev = wait_pixels(x, rect, ready, proc)
        for i in range(n):
            # Ctrl+A targets the query field. Time the replacing keystroke
            # through the first *different* teal selected result row.
            x.press("Control_L", "a")
            key = str(1 + i % 9)
            prev = event(
                phase,
                i,
                key,
                rect,
                lambda im, prev=prev: ready(im) and changed(im, prev),
            )
        metrics[phase] = process_stats(proc.pid)
        x.grab().save(args.output / f"{phase}.png")
        frame_boundary(args, 3)
        x.press("Escape")
        wait_pixels(x, rect, lambda im: teal(im) < 200, proc)
        sleep(0.12)

    frame_boundary(args, 1)
    type_row("input", args.inputs)
    frame_boundary(args, 2)
    search("query", args.queries)
    if args.frame_metrics:
        read_frames(args.output, metrics)
        # A manual-order edit may update its own summary, never reload a group.
        reads = metrics["input"]["repository_reads"]
        assert reads["summary_rows"] == reads["summary_queries"], reads
        assert reads["sheet_reads"] == 0 and reads["quick_queries"] == 0, reads
    with sqlite3.connect(db_path) as db:
        metrics["touched_sheets"] = db.execute(
            "SELECT COUNT(*) FROM sheets WHERE head_rev>0"
        ).fetchone()[0]
        metrics["changes"] = db.execute("SELECT COUNT(*) FROM changes").fetchone()[0]
    metrics["end"] = process_stats(proc.pid)
    metrics["read_io"] = {}
    for phase, prev in [("input", "start"), ("query", "input")]:
        metrics["read_io"][phase] = {
            key: metrics[phase][key] - metrics[prev][key] for key in ("syscr", "rchar")
        }
    with (args.output / "samples.csv").open("w", newline="") as f:
        writer = csv.writer(f)
        writer.writerow(("phase", "index", "key", "visible_ms", "main_thread_cpu_ms"))
        writer.writerows(samples)
    for phase in ("input", "query"):
        values = [s for s in samples if s[0] == phase]
        metrics[phase]["total"] = len(values)
        metrics[phase]["first_visible_ms"] = values[0][3]
        metrics[phase]["hot_visible_ms"] = summary([v[3] for v in values[1:]])
        metrics[phase]["hot_main_cpu_ms"] = summary([v[4] for v in values[1:]])
        metrics[phase]["slow"] = sum(
            v[3] > (100 if phase == "query" else 33) for v in values
        )
    print(json.dumps(metrics, indent=2), flush=True)
    assert metrics["changes"] == args.inputs
    (args.output / "summary.json").write_text(json.dumps(metrics, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--frame-metrics",
        action="store_true",
        help="Collect GPUI histograms from a build with --features frame-metrics",
    )
    parser.add_argument("--inputs", type=int, default=1000)
    parser.add_argument("--queries", type=int, default=100)
    parser.add_argument("--writer", default="target/release/writer")
    parser.add_argument("--xvfb", default=shutil.which("Xvfb"))
    parser.add_argument("--icd", default=None)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if min(args.inputs, args.queries) < 2:
        parser.error("each phase requires at least two samples")
    if not args.xvfb:
        parser.error("supply --xvfb /path/to/Xvfb")
    args.output.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(prefix="writer-scale-") as root:
        run(args, root)
