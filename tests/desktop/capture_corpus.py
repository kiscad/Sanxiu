#!/usr/bin/env python3
"""C18 offline replay. Linux, strace, libseccomp, built dev extension and its Playwright Chromium.
Run from workspace root: python3 -B tests/desktop/capture_corpus.py target/release/writer
"""

import argparse
import base64
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from contextlib import closing
from pathlib import Path

from x11 import profile, require

ROOT = Path(__file__).resolve().parents[2]
EXT = ROOT / "extensions/capture"
FIX = ROOT / "tests/fixtures/capture"
sys.path[:0] = [str(EXT / "tests"), str(FIX / "c18")]
from inputs import SOCIAL, WEB, png, social, web_inputs
from journey import deny_ip


def sha(body):
    return hashlib.sha256(body).hexdigest()


def build():
    out = subprocess.check_output(
        [
            "cargo",
            "test",
            "--offline",
            "--locked",
            "-p",
            "writer-store",
            "-j",
            "2",
            "--test",
            "capture_corpus",
            "--no-run",
            "--message-format=json",
        ],
        cwd=ROOT,
    )
    return next(
        item["executable"]
        for item in map(json.loads, out.splitlines())
        if item.get("executable") and item["target"]["name"] == "capture_corpus"
    )


class Run:
    def __init__(self, root, binary):
        self.root = root
        self.env = profile(root)
        self.env["SANXIU_PROFILE"] = "dev"
        self.vault = Path(self.env["WRITER_DATA_DIR"])
        self.spool = Path(self.env["XDG_CONFIG_HOME"]) / "sanxiu-dev/capture-v1"
        self.binary = shutil.copy2(binary, root / "writer")
        self.probe = shutil.copy2(build(), root / "annotations")
        self.calls = 0
        self.node = shutil.which("node")
        self.env["C18_CHROME"] = subprocess.check_output(
            [self.node, "-p", "require('playwright').chromium.executablePath()"], cwd=EXT, text=True
        ).strip()
        shutil.copytree(EXT / "build/dev", root / "extension")
        self.extension = sha(
            b"".join(p.read_bytes() for p in sorted((root / "extension").iterdir()) if p.is_file())
        )
        (root / ".c18").write_bytes(b"disposable capture corpus")
        deny_ip()

    def offline(self, *cmd, body=None, phase=""):
        trace = self.root / "trace"
        log = subprocess.run(
            [
                "strace",
                "-f",
                "-qq",
                "-e",
                "trace=socket,connect",
                "-e",
                "inject=socket:error=EACCES",
                "-o",
                trace,
                *cmd,
            ],
            input=body,
            check=False,
            env=self.env | {"C18_PHASE": phase},
            cwd=self.root,
            capture_output=True,
            timeout=35,
        )
        self.calls += 1
        require(b"NONPUBLIC" not in log.stdout + log.stderr, "sensitive CLI output")
        require("AF_INET" not in trace.read_text(), f"IP socket attempt: {cmd}")
        require(log.returncode == 0, f"{cmd} {log.stderr.decode()} {log.stdout.decode()[:1000]}")
        return log.stdout

    def cli(self, *args, doc=None):
        body = None if doc is None else json.dumps(doc, ensure_ascii=False).encode()
        return json.loads(self.offline(self.binary, "capture", *args, body=body))

    def browser(self, pages):
        self.offline(self.binary, "new-sheet", body=b"Untouched notebook")
        require(self.cli("bind")["bound"], "bind")
        subprocess.run(
            [sys.executable, "-IB", "host/install.py", "--browser", "testing"],
            cwd=EXT,
            env=self.env,
            check=True,
            stdout=sys.stderr,
        )
        (self.root / "pages.json").write_text(json.dumps(pages))
        browser = json.loads(
            subprocess.check_output(
                [self.node, Path(__file__).with_suffix(".mjs")], cwd=EXT, env=self.env, timeout=135
            )
        )
        shutil.rmtree(self.spool.parent.parent / "google-chrome-for-testing")
        shutil.rmtree(self.env["XDG_CACHE_HOME"])
        (self.root / "pages.json").unlink()
        shutil.rmtree(self.root / "extension")
        return browser


def fixtures():
    fixture = FIX / "browser/articles.mjs"
    require(
        sha(fixture.read_bytes()) == "46ade24f5aae04d1ac4a4b9c0066a4c36df6d4871533e16806c2b3b1c21ec8e7",
        "unreviewed browser fixture",
    )
    data = json.loads(
        subprocess.check_output(
            [
                "node",
                "--input-type=module",
                "-e",
                "import * as data from './articles.mjs'; console.log(JSON.stringify(data));",
            ],
            cwd=fixture.parent,
        )
    )
    return web_inputs(data)


def same(actual, expected, field):
    require(actual == expected, f"{field}: {str(actual)[:150]!r} != {str(expected)[:150]!r}")


def social_truth(key, doc):
    layout, first, last, _, _ = SOCIAL[key]
    roles = {">": "continuation", "?": "reply", ":": "quote", "/": "repost", "+": "comment"}
    names = {"A": "阿河", "B": "丁萤", "C": "李岚"}
    seq = []
    owners = {}
    for token in layout.split():
        if token.startswith("@"):
            owner = token[1]
            seq.append(
                {"kind": "image", "post_id": owner, "author": owners[owner], "image": png(int(token[2:]))}
            )
        else:
            by, k, sep, parent = re.fullmatch(r"([ABC])(\w+)([>?:/+]?)(\w*)", token).groups()
            owners[k] = names[by]
            seq.append(
                {
                    "kind": "post",
                    "author": names[by],
                    "post_id": k,
                    "relation": roles.get(sep, "original"),
                    "parent_id": parent,
                }
            )
    same(len(seq), len(doc["blocks"]), key)
    for i, b in enumerate(seq):
        b["text"] = doc["blocks"][i]["text"]
        if key == "X04":
            b["url"] = "https://x.com/river/status/404" + str(i + 1)
    require(seq[0]["text"].startswith(first) and seq[-1]["text"].endswith(last), key)
    return {
        "title": "野外笔记 " + key,
        "author": "阿河",
        "url": doc["url"].split("?")[0],
        "scope": "full",
        "blocks": seq,
        "note": "分享卡片文案，仅供我复查路线" if key == "W08" else "",
    }


def selection(row, key, blocks, where):
    i, quote = where
    text = blocks[i]["text"].encode()
    start = text.index(quote.encode())
    same(text.count(quote.encode()), 1, key)
    return {
        "id": key,
        "source": row["source_id"],
        "revision": row["revision_id"],
        "quote": quote,
        "range": {"block": i, "start": start, "end": start + len(quote.encode())},
    }


def check_copy(article, expected, folder):
    s = article["summary"]
    for name in ["title", "author", "scope", "url"]:
        same(s[name], expected[name], name)
    same(article["gaps"], [], "gaps")
    same(article["notes"], [expected["note"]] if expected.get("note") else [], "private notes")
    same(s["missing_images"], 0, "missing")
    blocks = article["blocks"]
    same(len(blocks), len(expected["blocks"]), "length")
    markdown = (folder / "article.md").read_text()
    require(not re.search(r"writer-local:|private-mark-|分享卡片文案|utm_source", markdown), "private export")
    unescaped = re.sub(r"\\([!-/:-@\[-`{-~])", r"\1", markdown)
    require(s["author"] in unescaped and s["url"] in unescaped, "export byline")
    cursor = unescaped.index(s["url"]) + len(s["url"])
    image_files = []
    posts = {b["post_id"]: i for i, b in enumerate((b for b in blocks if b["kind"] == "post"), 1)}
    roles = {
        "original": "原帖",
        "continuation": "续帖",
        "reply": "回复",
        "comment": "评论",
        "quote": "引用",
        "repost": "转发语",
    }
    for i, (b, want) in enumerate(zip(blocks, expected["blocks"])):
        w = {k: v for k, v in want.items() if v}
        if w.get("image"):
            data = base64.b64decode(w["image"], validate=True)
            w["image"] = sha(data)
            file = w["image"] + ".png"
            same((folder / file).read_bytes(), data, "PNG")
            image_files.append(file)
        same({k: v for k, v in b.items() if v}, w, f"block {i}")
        before = unescaped[cursor : unescaped.index(b["text"], cursor)]
        if b["kind"] == "post":
            require(
                f"第 {posts[b['post_id']]} 帖 · {b['author']}" in before and roles[b["relation"]] in before,
                "post byline",
            )
            if b["parent_id"]:
                require(f"关联第 {posts[b['parent_id']]} 帖" in before, "parent")
        if b["kind"] == "image" and b["post_id"]:
            require(f"第 {posts[b['post_id']]} 帖配图    {b['author']}" in before, "image owner")
        if b["kind"] in ("code", "table"):
            require("\n" + b["text"] + "\n" in markdown, "code or table")
        if b["url"]:
            require(b["url"] in markdown, "block link")
        cursor = unescaped.index(b["text"], cursor) + len(b["text"])
    same(s["saved_images"], len(image_files), "image count")
    same(re.findall(r"!\[.*?\]\(([^)]+)\)", markdown), image_files, "relative image links")
    same({f.name for f in folder.iterdir()}, {"article.md", *image_files}, "export files")


def exceptions(key, article, md):
    blocks = article["blocks"]
    summary = article["summary"]
    texts = [b["text"] for b in blocks]
    if key == "E01":
        same(texts, ["这是仅供预览的开头。"], key)
        same(summary["scope"], "preview", key)
        require("仅存预览" in md, key)
    if key == "E02":
        same(summary["scope"], "partial", key)
        require("长微博未展开" in md and "可见首行" in md, key)
    if key == "E03":
        same([(b["kind"], b["author"]) for b in blocks], [("gap", ""), ("post", "丁萤")], key)
        require(blocks[1]["relation"] == "repost" and "只留转发意见" in md, key)
    if key == "E04":
        hashes = [b["image"] for b in blocks if b["kind"] == "image"]
        require(len(hashes) == 3 and hashes[0] and hashes[0] == hashes[1] and hashes[2] == "", key)
        same(md.count(hashes[0]), 2, key)
        require("缺图" in md, key)
    if key == "E05":
        require(not blocks[1]["author"] and not blocks[1]["relation"] and "未核对" in md, key)
    if key == "E06":
        same(texts, ["竹林以北。"] * 3, key)
    if key == "E07":
        same(texts, ["允许保存。", "非活动链接"], key)
        require(not any(b["url"] for b in blocks), key)
    if key == "E08":
        same(texts, ["保留正文。", "坏图", "交互图"], key)
        require(blocks[2]["kind"] == "gap" and "缺图" in md and "嵌入内容未保存" in md, key)
    if key == "E09":
        same(texts, ["信件正文。", "链接已去除"], key)
        require(not any(b["url"] for b in blocks), key)
    if key == "E10":
        same(texts, ["断点前的正文。", "传输中断"], key)
        require("缺图" in md, key)
    same(
        (summary["saved_images"], summary["missing_images"]),
        (2 if key == "E04" else 0, int(key in {"E04", "E08", "E10"})),
        key,
    )
    require(
        not re.search(
            "排除|NONPUBLIC|writer-local:|unsubscribe", json.dumps(article, ensure_ascii=False) + md
        ),
        key,
    )


def annotations(run, jobs, phase):
    (run.root / "checks.json").write_text(json.dumps(jobs))
    run.offline(run.probe, "--ignored", "--exact", "corpus_annotations", phase=phase)


def verify(run, pages, truth, inputs):
    browser = run.browser(pages)
    requests = browser.pop("requests")
    require(set(browser["blocked"]) == {"https://media.example.net/chart.png"}, "unexpected request")
    pending = run.spool / "pending"
    receipts = run.spool / "receipts"
    lost = requests["E10"] + ".json"
    saved = (pending / lost).read_bytes()
    for p in pending.glob("*.json"):
        require(
            not re.search(rb"NONPUBLIC|unsubscribe|writer-local:", p.read_bytes()), "unsafe native payload"
        )
    same(run.cli("drain"), {"committed": 26, "failed": 0, "deferred": 0}, "delivery")
    ack = (receipts / lost).read_bytes()
    (receipts / lost).unlink()
    with (pending / lost).open("xb") as stream:
        os.fchmod(stream.fileno(), 0o600)
        stream.write(saved)
    same(run.cli("drain")["committed"], 1, "replay")
    same((receipts / lost).read_bytes(), ack, "lost ack")
    for key, doc in inputs.items():
        requests[key] = run.cli("save", doc=doc)["request_id"]
    rows = {row["request_id"]: row for row in run.cli("list")}
    same(len(rows), 50, "distinct sources")
    same(set(rows), set(requests.values()), "request IDs")
    ids = {k: rows[rid] for k, rid in requests.items()}
    jobs = []
    errors = {}
    same(set(ids), set(truth) | {f"E{i:02}" for i in range(1, 11)}, "complete run")
    for key, row in sorted(ids.items()):
        try:
            article = run.cli("show", row["source_id"], row["revision_id"])
            out = run.root / key
            require(run.cli("export", row["source_id"], out)["exported"], key)
            if key.startswith("E"):
                exceptions(key, article, (out / "article.md").read_text())
                if key == "E04":
                    files = list(out.glob("*.png"))
                    same(len(files), 1, key)
                    same(files[0].read_bytes(), base64.b64decode(pages[-1]["png"]), key)
                if key == "E06":
                    jobs.append(selection(row, key, inputs[key]["blocks"], (2, "竹林以北")))
            else:
                same(row["platform"], {"X": "x", "W": "weibo"}.get(key[0], "web"), key)
                check_copy(article, truth[key], out)
                target = WEB[key] if key in WEB else SOCIAL[key][3:]
                jobs.append(selection(row, key, truth[key]["blocks"], target))
        except (AssertionError, ValueError, KeyError, IndexError, OSError) as error:
            errors[key] = str(error)
    if errors:
        print("Preliminary checks", errors, file=sys.stderr, flush=True)
    annotations(run, jobs, "create")
    # Change just the page text. Previously saved coordinates must stay on the first edition.
    revised = truth["S09"] | {"blocks": [{"kind": "paragraph", "text": "改版后删除了原句。"}]}
    newer = run.cli("save", doc=revised)
    same(newer["source_id"], ids["S09"]["source_id"], "new edition")
    require(newer["revision_id"] != ids["S09"]["revision_id"], "S09 unchanged")
    same(
        run.cli("save", doc=inputs["W07"] | {"url": "https://m.weibo.cn/status/W07"})["source_id"],
        ids["W07"]["source_id"],
        "same Weibo",
    )
    database = run.vault / "capture-v1/catalog.sqlite"
    with closing(sqlite3.connect(database)) as db:
        same(
            db.execute("SELECT COUNT(*) FROM events WHERE request=?", (requests["E10"],)).fetchone(),
            (1,),
            "E10 duplicate",
        )
        db.execute(
            "UPDATE anchors SET ranges='[]' WHERE citation=1 AND revision=?", (ids["E06"]["revision_id"],)
        )
        db.commit()
        annotations(run, jobs, "corrupt")
        db.execute(
            "UPDATE anchors SET ranges=(SELECT ranges FROM anchors WHERE citation=0 AND revision=?) WHERE citation=1 AND revision=?",
            (ids["E06"]["revision_id"],) * 2,
        )
        db.commit()
    annotations(run, jobs, "verify")
    with closing(sqlite3.connect(run.vault / "library.sqlite")) as db:
        rows = db.execute(
            "SELECT c.source FROM sheets s JOIN checkpoints c ON s.id=c.sheet_id AND s.head_rev=c.rev"
        ).fetchall()
        same(rows, [("Untouched notebook",)], "E07 notebook isolation")
    # E09. Scan queue, private catalogue and restored catalogue, not raw browser input.
    package = run.root / "portable"
    run.cli("pack", package)
    run.env["WRITER_DATA_DIR"] = str(run.root / "other")
    run.offline(run.binary, "new-sheet", body=b"Destination")
    require(run.cli("unpack", package, "--apply")["imported"], "restore")
    restored = run.cli("show", ids["E09"]["source_id"])
    same([b["text"] for b in restored["blocks"]], ["信件正文。", "链接已去除"], "restored text")
    for directory in (
        run.spool,
        run.vault / "capture-v1",
        run.root / "other/capture-v1",
        Path(run.env["XDG_CACHE_HOME"]),
    ):
        for f in directory.rglob("*"):
            if f.is_file():
                require(
                    not re.search(rb"NONPUBLIC|/unsubscribe/email", f.read_bytes()), "private fields on disk"
                )
    return browser, errors


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    args = p.parse_args()
    pages, truth = fixtures()
    inputs = dict(social())
    truth.update({k: social_truth(k, inputs[k]) for k in SOCIAL})
    same(set(truth), {f"{c}{n:02d}" for c in "XWSB" for n in range(1, 11)}, "corpus")
    frozen = sha(json.dumps([pages, truth, inputs, WEB, SOCIAL], sort_keys=True).encode())
    same(frozen, "b4bc00f3946ccec3aa74f4168801352ae8477a6d4c4a085cf4c6d2c825a8236f", "C18 v1 fixture digest")
    with tempfile.TemporaryDirectory(prefix="c18-") as temp:
        run = Run(Path(temp), args.binary.resolve())
        browser, errors = verify(run, pages, truth, inputs)
        groups = {
            group: sum(key.startswith(group) and key not in errors for key in truth) for group in "XWSB"
        }
        print(
            json.dumps(
                {
                    "fingerprint": frozen,
                    "browser": browser,
                    "errors": errors,
                    "extension": run.extension,
                    "binary": sha(run.binary.read_bytes()),
                    "offline_processes": run.calls,
                    "groups": groups,
                    "normal_passes": sum(groups.values()),
                    "synthetic_threshold": sum(groups.values()) >= 36 and min(groups.values()) >= 8,
                    "run_type": "regression",
                    "anomalies": 10 - sum(k.startswith("E") for k in errors),
                    "slots_09_10": {key: key not in errors for key in sorted(truth) if int(key[1:]) >= 9},
                    "blind_holdouts": 0,
                    "web_extraction": "B/S synthetic pages",
                    "structured_input": "X/W authored JSON",
                    "live_platforms_tested": 0,
                },
                ensure_ascii=False,
                indent=2,
            )
        )
        return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
