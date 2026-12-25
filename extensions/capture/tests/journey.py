#!/usr/bin/env python3
"""Run two real toolbar captures and cite one of them offline in a private X11 desktop."""

import ctypes as c
import errno
import hashlib
import json
import shutil
import socket
import sqlite3
import subprocess
import sys
from contextlib import closing
from pathlib import Path
from time import monotonic, sleep

from PIL import Image

BASE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BASE.parents[1] / "tests" / "desktop"))
from x11 import Case, main, require

URL = "https://learning.example.org/notes/coin"
NOTE = "My study notebook"
WITNESS = "另一篇未打开的笔记\n不要改动这行。"
ARTICLE = {
    "url": URL,
    "tracked": URL + "?utm_source=reading&utm_medium=share",
    "title": "两次投掷能说明什么",
    "author": "江禾",
    "first": "先记下两次投掷。一正一反，还不足以判断硬币是否均匀。",
    "second": "With small samples the result is uncertain. 多做几轮，再比较各组正面的比例。",
    "last": "若要核对这个结论，先写明每轮的次数和停止条件。",
    "note": "为什么在小样本下会失效",
}
QUOTE = "small samples"


def deny_ip():
    """Deny IP sockets in this test and its future children. Keep local X11 and D-Bus."""

    class Comparison(c.Structure):
        _fields_ = [
            ("arg", c.c_uint),
            ("op", c.c_int),
            ("a", c.c_uint64),
            ("b", c.c_uint64),
        ]

    sec = c.CDLL("libseccomp.so.2")
    sec.seccomp_init.restype = c.c_void_p
    sec.seccomp_rule_add_array.argtypes = [
        c.c_void_p,
        c.c_uint32,
        c.c_int,
        c.c_uint,
        c.POINTER(Comparison),
    ]
    sec.seccomp_load.argtypes = sec.seccomp_release.argtypes = [c.c_void_p]
    sec.seccomp_release.restype = None
    ctx = sec.seccomp_init(0x7FFF0000)  # SCMP_ACT_ALLOW
    require(ctx, "seccomp_init failed")
    try:
        syscall = sec.seccomp_syscall_resolve_name(b"socket")
        require(syscall >= 0, "socket syscall unavailable")
        for af in (socket.AF_INET, socket.AF_INET6):
            cmp = Comparison(0, 4, af, 0)  # SCMP_CMP_EQ
            require(
                sec.seccomp_rule_add_array(
                    ctx, 0x50000 | errno.EACCES, syscall, 1, c.byref(cmp)
                )
                == 0,
                "seccomp rule failed",
            )
        require(sec.seccomp_load(ctx) == 0, "seccomp_load failed")
    finally:
        sec.seccomp_release(ctx)
    for af in (socket.AF_INET, socket.AF_INET6):
        try:
            with socket.socket(af):
                raise AssertionError("IP socket unexpectedly available")
        except PermissionError as exc:
            require(exc.errno == errno.EACCES, "Unexpected socket error")


class Journey(Case):
    def check(self, step, **fields):
        self.record["checks"].append({"step": step, **fields, "ok": True})

    def cli(self, *args):
        return json.loads(self.run(self.binary, "capture", *args))

    def catalog(self, query):
        path = self.vault / "capture-v1/catalog.sqlite"
        with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
            return db.execute(query).fetchall()

    def browser(self):
        node = shutil.which("node")
        env = {
            **self.env,
            "SANXIU_TEST_ROOT": str(self.root),
            "SANXIU_TEST_CHROME": subprocess.check_output(
                [node, "-p", "require('playwright').chromium.executablePath()"],
                cwd=BASE,
                text=True,
            ).strip(),
        }
        self.run(
            sys.executable, "-IB", BASE / "host/install.py", "--browser", "testing"
        )
        (self.root / "article.json").write_text(json.dumps(ARTICLE))
        chart = self.root / "chart.png"
        Image.new("RGB", (600, 160), "#357d70").save(chart)
        result = json.loads(
            subprocess.check_output(
                [node, "tests/journey.mjs"], cwd=BASE, env=env, text=True, timeout=75
            )
        )
        self.check("toolbar_full_close_tab_selection_note", **result)
        # Remove the entire temporary Chrome profile, including its HTTP cache.
        profile = Path(self.env["XDG_CONFIG_HOME"]) / "google-chrome-for-testing"
        require(profile.resolve().is_relative_to(self.root), "Unexpected profile path")
        shutil.rmtree(profile)
        deny_ip()
        self.check("chrome_removed_ipv4_ipv6_denied")
        return chart.read_bytes()

    def receive(self):
        queue = Path(self.env["XDG_CONFIG_HOME"]) / "sanxiu-dev/capture-v1"
        pending = queue / "pending"
        receipts = queue / "receipts"
        files = {p.name: p.read_bytes() for p in pending.glob("*.json")}
        require(len(files) == 3, "Expected full, selection and note")
        report = self.cli("drain")
        require(report == {"committed": 3, "failed": 0, "deferred": 0}, str(report))
        expected = {name: json.loads((receipts / name).read_bytes()) for name in files}
        for name, body in files.items():
            ack = expected[name]
            require(
                ack["status"] == "committed"
                and ack["digest"] == hashlib.sha256(body).hexdigest(),
                "Bad acknowledgement",
            )
            # Simulate a commit that survived a crash but lost its receipt.
            (receipts / name).unlink()
            with (pending / name).open("xb") as f:
                (pending / name).chmod(0o600)
                f.write(body)
        self.cli("drain")
        require(not list(pending.glob("*.json")), "Replay left a request pending")
        require(
            {name: json.loads((receipts / name).read_bytes()) for name in files}
            == expected,
            "Replay changed receipts",
        )
        require(self.cli("drain")["committed"] == 0, "Replay did not settle")
        self.check(
            "replayed_unchanged_requests_after_lost_receipts", requests=len(files)
        )

    def versions(self, image):
        rows = self.cli("list")
        require(
            len(rows) == 1 and rows[0]["scope"] == "full" and rows[0]["versions"] == 2,
            "Expected one source, default full version",
        )
        source = rows[0]["source_id"]
        versions = self.cli("versions", source)
        require(
            len(versions) == 2
            and all(v["url"] == URL and v["source_id"] == source for v in versions),
            "Tracking fields or source identity mismatch",
        )
        by_scope = {v["scope"]: v["revision_id"] for v in versions}
        require(set(by_scope) == {"full", "selection"}, "Missing revision")
        events = self.catalog(
            "SELECT r.scope,e.note FROM events e JOIN revisions r ON r.id=e.revision WHERE e.undone=0 ORDER BY r.scope"
        )
        require(
            events == [("full", ""), ("selection", ARTICLE["note"])],
            "Save or note duplicated, or note assigned to wrong event",
        )
        selected = self.cli("show", source, by_scope["selection"])
        require(
            [b["text"] for b in selected["blocks"]] == [ARTICLE["second"]],
            "Selection includes adjacent content",
        )
        full = self.cli("show", source, by_scope["full"])
        require(full == self.cli("show", source), "Default lost full reading version")
        require(
            [b["text"] for b in full["blocks"]]
            == [
                ARTICLE["title"],
                ARTICLE["first"],
                ARTICLE["second"],
                "分组记录",
                ARTICLE["last"],
            ],
            "Incomplete article",
        )
        require(
            full["notes"] == [ARTICLE["note"]] and full["summary"]["saved_images"] == 1,
            "Offline note or image mismatch",
        )
        dest = self.root / "export"
        require(self.cli("export", source, dest)["exported"], "Cannot export article")
        require(
            [p.read_bytes() for p in dest.glob("*.png")] == [image],
            "Exported image differs from browser input",
        )
        self.check(
            "one_source_two_intents_two_versions",
            events=len(events),
            notes=len(full["notes"]),
            image_sha256=hashlib.sha256(image).hexdigest(),
        )
        return by_scope

    def picture(self, name, expected=True):
        frame = self.shot(name).convert("RGB")
        pixels = sum(
            n
            for n, (r, g, b) in frame.getcolors(frame.width * frame.height)
            if abs(r - 53) < 4 and abs(g - 125) < 4 and abs(b - 112) < 4
        )
        require(pixels > 5000 if expected else pixels < 100, "Wrong chart visibility")
        self.check(name, pixels=pixels)
        return frame

    def switch_version(self, name, direction):
        self.click(1298, 25)
        # Locate the active row by its coloured right edge. Additional controls
        # above the list can shift both rows together.
        panel = self.shot(name).convert("RGB")
        ys = [y for y in range(210, 600) if panel.getpixel((1068, y)) == (20, 94, 85)]
        require(25 <= len(ys) <= 36, "Cannot locate selected reading version")
        self.click(570, ys[len(ys) // 2] + direction * 41)
        sleep(0.5)

    def highlight(self, frame):
        # Compare the rendered words and their highlight, independent of scroll
        # offset. The test profile is always in the light theme.
        area = frame.convert("RGB").crop((325, 145, 1035, 350))
        coloured = [
            (x, y)
            for y in range(area.height)
            for x in range(area.width)
            if all(
                abs(a - b) < 4 for a, b in zip(area.getpixel((x, y)), (199, 227, 218))
            )
        ]
        require(len(coloured) > 900, "No visible highlight in the reading area")
        xs, ys = zip(*coloured)
        box = (min(xs), min(ys), max(xs) + 1, max(ys) + 1)
        return hashlib.sha256(area.crop(box).tobytes()).hexdigest()

    def journey(self):
        self.env["SANXIU_PROFILE"] = "dev"
        self.record["journey_sha256"] = {
            p.name: hashlib.sha256(p.read_bytes()).hexdigest()
            for p in (BASE / "tests").glob("journey.*")
        }
        self.seed(NOTE, WITNESS)
        (self.vault / "preferences.json").write_text(
            json.dumps({"chinese": True, "theme": "light", "continuous_mode": False})
        )
        require(self.cli("bind")["bound"], "Browser binding failed")
        image = self.browser()
        self.receive()
        versions = self.versions(image)
        self.expect("unchanged_before_reading", [NOTE, WITNESS])
        with self.open():
            self.key("F10", *(["Up"] * 10), "Return")
            sleep(0.7)
            self.shot("inbox")
            self.key("Return")
            sleep(0.8)
            self.picture("full")
            self.switch_version("details", -1)
            self.picture("selection-version", expected=False)
            self.switch_version("selection-details", 1)
            self.picture("full-again")
            self.key("Delete", "ctrl+v", "ctrl+z")
            self.expect("protected", [NOTE, WITNESS])
            self.key("ctrl+f")
            self.type_text(QUOTE)
            self.key("Return")
            sleep(0.5)
            fingerprint = self.highlight(self.shot("selected"))
            self.key("ctrl+Return")
            deadline = monotonic() + 12
            while True:
                anchors = self.catalog(
                    "SELECT revision,quote,ranges FROM anchors WHERE citation AND confirmed"
                )
                if anchors:
                    break
                require(monotonic() < deadline, "Citation never confirmed")
                sleep(0.1)
            require(
                len(anchors) == 1 and anchors[0][:2] == (versions["full"], QUOTE),
                "Wrong quote or version",
            )
            ranges = json.loads(anchors[0][2])
            start = ARTICLE["second"].encode().index(QUOTE.encode())
            require(
                ranges
                == [{"block": 2, "start": start, "end": start + len(QUOTE.encode())}],
                "Expected quoted text in second paragraph",
            )
            self.check("confirmed_quote", block=2, version="full")
            self.key("Escape", "Escape")
            sleep(0.5)
            self.shot("note")
            stored = self.rows()[0][-1]
            require(
                NOTE in stored
                and "> " + QUOTE in stored
                and "writer-local://citation/" in stored,
                "Missing quote",
            )
            require(
                all(
                    ARTICLE[k] not in stored
                    for k in ("first", "second", "last", "note")
                ),
                "Unselected material in note",
            )
            self.key("ctrl+z")
            self.expect("single_undo", [NOTE, WITNESS])
            self.key("ctrl+shift+z")
            self.expect("single_redo", [stored, WITNESS])
        with self.open():
            self.expect("restart_persisted", [stored, WITNESS])
            self.shot("restart")
            self.click(882, 254, modifier="ctrl")
            sleep(0.75)
            returned = self.picture("return")
            require(
                self.highlight(returned) == fingerprint,
                "Returned to a different passage",
            )
            self.check("same_highlight_after_restart", text_render_sha256=fingerprint)
            self.key("Escape", "Escape")
            sleep(0.4)
            self.expect("return_did_not_edit_note", [stored, WITNESS])
        require(
            len(self.catalog("SELECT request FROM events")) == 2,
            "Extra events after restart",
        )
        self.check("events_still_unique")


if __name__ == "__main__":
    raise SystemExit(main(Journey, ("journey",)))
