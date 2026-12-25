"""C18 v1. All text and PNGs are authored here or in ../browser/articles.mjs.

Each social input is an authorized structured submission. The browser is never
asked to parse a restricted domain. In these submissions image bytes and the
post ID are provided, but the image author must be recovered by Writer.

First complete v1 replay, 2026-12-23: B/S 20/20 synthetic web captures, X/W
20/20 structured imports, E 10/10 at the layers exercised. All eight 09/10
slots passed. None was independently blinded. The first run used Chromium
161.0.8219.4, Writer SHA-256
9b5badaf1014a97b24bb887c36c6f5aef2ce838329cf58a842aedb8834147093
and the exact v1 input and truth digest enforced by capture_corpus.py.
Subsequent passes also check the restored E09 catalogue and E07 notebook.
This does not establish real-site extraction, desktop rendering or UI recovery.
"""

import base64
import struct
import zlib


def png(n):
    # Hand-authored 8 by 8 colour swatches. Uncompressed DEFLATE keeps hashes stable.
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    rgb = bytes((45, 8 * n, 210 - n))
    data = (b"\0" + rgb * 8) * 8
    header = struct.pack(">IIBBBBB", 8, 8, 8, 2, 0, 0, 0)
    raw = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(data, 0))
        + chunk(b"IEND", b"")
    )
    return base64.b64encode(raw).decode()


def post(key, by, text, kind="original", parent=""):
    return {"kind": "post", "text": text, "author": by, "relation": kind, "post_id": key, "parent_id": parent}


def pic(owner, slot, caption):
    return {"kind": "image", "post_id": owner, "text": caption, "image": png(slot)}


def social():
    a, b, c = "阿河", "丁萤", "李岚"
    start = post("a", a, "河口有三处木桩。")
    again = post("a", a, "北坡仍有积雪。")
    share = post("b", b, "请从南坡进山。", "repost", "a")
    long = "".join(f"第{i}条样线从松林延伸到浅滩，测量时要避开潮水。" for i in range(1, 151))
    tail = [post(f"r{i}", a, f"第{i}站，记录水位。", "continuation", f"r{i - 1}") for i in range(2, 24)]
    rows = {
        "X01": [post("a", a, "先量水深，再决定是否过河。")],
        "X02": [start, pic("a", 1, "上游刻度"), pic("a", 2, "下游刻度")],
        "X03": [
            start,
            post("b", a, "第二根已断裂。", "continuation", "a"),
            post("c", a, "不要倚靠。", "continuation", "b"),
        ],
        "X04": [
            dict(start, url="https://x.com/river/status/4041"),
            dict(post("b", a, "从这里向东走。", "continuation", "a"), url="https://x.com/river/status/4042"),
            dict(post("c", a, "能看见浅滩。", "continuation", "b"), url="https://x.com/river/status/4043"),
        ],
        "X05": [post("a", a, "水位只代表早晨。"), post("b", b, "傍晚会变深。", "quote", "a")],
        "X06": [
            start,
            post("b", c, "桥还通吗？", "reply", "a"),
            post("c", a, "只能走西桥。", "continuation", "a"),
        ],
        "X07": [
            start,
            post("b", a, "东线看潮汐。", "continuation", "a"),
            post("c", a, "西线看降雨。", "continuation", "a"),
        ],
        "X08": [post("a", a, "风浪渐起。\nPaddle 🛶 with José.\n请结伴。")],
        "X09": [
            post("a", a, "地图上的蓝线是旧河道。"),
            pic("a", 3, "旧地图"),
            post("q", c, "实测线在右边。", "quote", "a"),
            pic("q", 4, "实测航迹"),
        ],
        "X10": [
            post("r1", a, "起点在西桥。"),
            *tail,
            post("r24", a, "结论仅适用于枯水期。", "continuation", "r23"),
        ],
        "W01": [again],
        "W02": [again, *(pic("a", i + 4, f"样方{i}") for i in range(1, 10))],
        "W03": [share, again],
        "W04": [post("c", c, "南坡的桥今天关闭。", "repost", "b"), share, again],
        "W05": [share, pic("b", 14, "新路线"), again, pic("a", 15, "旧雪线")],
        "W06": [post("a", a, "展开后共一百五十段。" + long + "最后一段需要水鞋。")],
        "W07": [post("a", a, "同一条山径可由两处进入。")],
        "W08": [post("a", a, "放晴后出发。")],
        "W09": [post("a", a, "这棵树去年开花。"), post("b", b, "这棵树去年开花。", "comment", "a")],
        "W10": [
            post("b", b, "东侧已封路。", "repost", "a"),
            pic("b", 16, "路障"),
            post("a", a, "南坡行记。" + long + "直到河口。"),
            pic("a", 17, "山林"),
            pic("a", 18, "河口"),
        ],
        "E02": [post("a", a, "可见首行，后续折叠…")],
        "E03": [post("b", b, "只留转发意见。", "repost", "missing")],
        "E05": [start, post("b", "", "未署名的补充。", "continuation", "a")],
        "E06": [{"kind": "paragraph", "text": "竹林以北。"} for _ in range(3)],
    }
    for key, blocks in rows.items():
        if key.startswith("X") or key == "E05":
            url = "https://x.com/river/status/" + (
                "4042" if key == "X04" else "61" + str(ord(key[0])) + key[1:]
            )
        elif key == "E06":
            url = "https://forest.example.org/notes/repeat"
        else:
            url = "https://weibo.com/12345/" + key
        doc = {
            "url": url + "?utm_source=fixture",
            "title": "野外笔记 " + key,
            "author": a,
            "scope": "full",
            "blocks": blocks,
        }
        if key == "W08":
            doc["note"] = "分享卡片文案，仅供我复查路线"
        if key == "E02":
            doc["gaps"] = ["长微博未展开"]
        yield key, doc


# Independent social oracle. Role, author, ID and parent appear in reading order.
# A photo is @ followed by owner ID and original swatch number. The selection
# block index is zero based and disambiguates W09's identical wording.
SOCIAL = {
    "X01": ("Aa", "先量水深", "是否过河。", 0, "再决定"),
    "X02": ("Aa @a1 @a2", "河口", "下游刻度", 1, "上游刻度"),
    "X03": ("Aa Ab>a Ac>b", "河口", "不要倚靠。", 1, "已断裂"),
    "X04": ("Aa Ab>a Ac>b", "河口", "浅滩。", 1, "这里向东"),
    "X05": ("Aa Bb:a", "水位", "变深。", 1, "傍晚"),
    "X06": ("Aa Cb?a Ac>a", "河口", "西桥。", 1, "桥还通吗"),
    "X07": ("Aa Ab>a Ac>a", "河口", "降雨。", 2, "西线"),
    "X08": ("Aa", "风浪渐起。\n", "\n请结伴。", 0, "🛶 with José"),
    "X09": ("Aa @a3 Cq:a @q4", "地图上", "实测航迹", 3, "实测航迹"),
    "X10": (
        "Ar1 " + " ".join(f"Ar{i}>r{i - 1}" for i in range(2, 25)),
        "起点",
        "枯水期。",
        23,
        "仅适用于枯水期",
    ),
    "W01": ("Aa", "北坡", "有积雪。", 0, "积雪"),
    "W02": ("Aa @a5 @a6 @a7 @a8 @a9 @a10 @a11 @a12 @a13", "北坡", "样方9", 8, "样方8"),
    "W03": ("Bb/a Aa", "请从南坡", "积雪。", 0, "南坡进山"),
    "W04": ("Cc/b Bb/a Aa", "南坡的桥", "积雪。", 0, "今天关闭"),
    "W05": ("Bb/a @b14 Aa @a15", "请从", "旧雪线", 1, "新路线"),
    "W06": ("Aa", "展开后", "需要水鞋。", 0, "第150条样线"),
    "W07": ("Aa", "同一条山径", "两处进入。", 0, "两处进入"),
    "W08": ("Aa", "放晴", "出发。", 0, "放晴后"),
    "W09": ("Aa Bb+a", "这棵树", "去年开花。", 1, "去年开花"),
    "W10": ("Bb/a @b16 Aa @a17 @a18", "东侧", "河口", 2, "直到河口"),
}

# Selections at the edges of chapters, tables, images and repeated sentences.
WEB = {
    "B01": (2, "小样本"),
    "B02": (2, "return n / 10\n\nprint"),
    "B03": (2, "roll();"),
    "B04": (3, "17\t19"),
    "B05": (2, "k/n"),
    "B06": (3, "后图"),
    "B07": (4, "重复一次。"),
    "B08": (5, "编号为丙"),
    "B09": (5, "一次结果"),
    "B10": (4, "E[X] = np"),
    "S01": (5, "stopping rule"),
    "S02": (2, "纸片背面"),
    "S03": (4, "样本量"),
    "S04": (3, "条件是独立"),
    "S05": (3, "实验方法"),
    "S06": (5, "后三轮。"),
    "S07": (2, "单独原稿"),
    "S08": (2, "信件内容"),
    "S09": (3, "只适用于独立样本"),
    "S10": (5, "按天汇总"),
}


def web_inputs(data):
    pages = {}
    truth = {}
    for article in data["articles"]:
        key = article["id"]
        url = article["url"]
        html = article["html"]
        blocks = article["expected"]
        if key == "S07":
            url = "https://newsletter.example.org/p/independent"
        if key in {"S01", "S09", "B10"}:
            extra = [
                f"Station {i}. The survey group checked the tide before walking to the next bridge. Wind and rain can move the crossing downstream."
                for i in range(1, 61)
            ]
            html = html.replace("</article>", "".join(f"<p>{p}</p>" for p in extra) + "</article>")
            blocks.extend({"kind": "paragraph", "text": p} for p in extra)
        pages[key] = {"id": key, "url": url, "html": html}
        for block in blocks:
            if block["kind"] == "image":
                block["image"] = data["png"]
        truth[key] = {
            "author": article["author"],
            "title": article["title"],
            "url": url,
            "scope": "full",
            "blocks": blocks,
        }
    extra = {
        "E09-private": "<article>must refuse before enqueue</article>",
        "E10": '<article><p>断点前的正文。</p><img alt="传输中断" src="/interrupted.png"></article>',
    }
    for key, html in (data["exceptions"] | extra).items():
        url = "https://learning.example.org/" + key
        if key == "E09-private":
            url += "?access_token=NONPUBLIC"
        pages[key] = {"id": key, "url": url, "html": html}
    pages["E10"]["png"] = data["png"]
    return list(pages.values()), truth
