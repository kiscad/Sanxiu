"""Summarize a private, local C19 trial without opening the app or its vault."""

import argparse
import csv
import re
import sys
from collections import Counter
from decimal import Decimal
from statistics import median

COLUMNS = [
    "day",
    "site",
    "device",
    "entry",
    "item",
    "want",
    "got",
    "gestures",
    "active_s",
    "total_s",
    "repair_min",
    "issue",
    "later",
    "observed_days",
    "find",
    "find_s",
    "unread_reason",
    "blocker",
]
SITES = {"x": "X", "weibo": "微博", "substack": "Substack", "web": "普通网页"}
SCOPES = {"link", "selection", "post", "thread", "repost", "article"}
SCOPES |= {s + "+img" for s in SCOPES if s != "link"}
LATER = {"read", "mark", "comment", "cite", "offline"}
CHOICES = {
    "site": SITES,
    "device": {"linux", "mac", "other"},
    "entry": {"extension", "selection", "app", "manual", "other"},
    "want": SCOPES,
    "got": SCOPES | {"none", "pending", "partial"},
    "issue": {
        "",
        "access",
        "transfer",
        "text",
        "image",
        "context",
        "read",
        "find",
        "other",
    },
    "find": {"", "hit", "miss"},
    "unread_reason": {"", "time", "forgot", "lost", "quality", "interest", "other"},
    "blocker": {
        "",
        "lost",
        "vault",
        "attribution",
        "claim",
        "egress",
        "secret",
        "edit",
        "restore",
        "other",
    },
}


def validate(row):
    """Error messages name only fixed column names, never cells or file paths."""
    for field, choices in CHOICES.items():
        if row[field] not in choices:
            raise ValueError(field)
    if row["day"] not in set("12345"):
        raise ValueError("day")
    if not re.fullmatch(r"[0-9]{1,8}", row["item"]):
        raise ValueError("item")
    row["item"] = int(row["item"])
    for field in ("gestures", "observed_days"):
        if not re.fullmatch(r"[0-9]{1,6}", row[field]):
            raise ValueError(field)
        row[field] = int(row[field])
    for field in ("active_s", "total_s", "repair_min", "find_s"):
        if field == "find_s" and not row["find"]:
            if row[field]:
                raise ValueError("find / find_s")
            continue
        if field == "total_s" and row["got"] == "pending":
            if row[field]:
                raise ValueError("got / total_s")
            row[field] = None
            continue
        if not re.fullmatch(r"[0-9]{1,9}(?:\.[0-9]{1,6})?", row[field]):
            raise ValueError(field)
        row[field] = Decimal(row[field])
    if row["total_s"] is not None and row["total_s"] < row["active_s"]:
        raise ValueError("active_s / total_s")
    row["later"] = set(row["later"].split("+")) if row["later"] else set()
    if not row["later"] <= LATER or ("read" in row["later"] and row["unread_reason"]):
        raise ValueError("later / unread_reason")
    if row["got"] in ("none", "pending") and (row["later"] or row["find"] == "hit"):
        raise ValueError("got / later / find")
    row["met"] = row["got"] in (row["want"], row["want"] + "+img")
    row["once"] = row["met"] and row["gestures"] == 1 and row["repair_min"] == 0
    return row


def load(stream):
    reader = csv.reader(stream, strict=True)
    if next(reader, None) != COLUMNS:
        raise ValueError("表头与 template.csv 不一致")
    rows = []
    for cells in reader:
        if not cells:
            continue
        try:
            if len(cells) != len(COLUMNS):
                raise ValueError("列数")
            rows.append(validate(dict(zip(COLUMNS, map(str.strip, cells)))))
        except ValueError as err:
            raise ValueError(f"第 {reader.line_num} 行，请检查 {err}") from None
    return rows


def midpoint(values):
    data = list(values)
    return format(median(data).normalize(), "f") if data else "—"


def codes(rows, field):
    counts = Counter(r[field] for r in rows if r[field])
    return "、".join(f"{key} × {n}" for key, n in sorted(counts.items())) or "—"


def table(headers, rows):
    return [
        "| " + " | ".join(map(str, row)) + " |"
        for row in (headers, ["---"] * len(headers), *rows)
    ]


def report(records, title="五日试用"):
    days = len({r["day"] for r in records})
    pending = sum(r["got"] == "pending" for r in records)
    lines = [
        f"## {title}",
        "",
        f"有尝试的使用日 {days}/5，全部尝试 {len(records)} 次，待入库 {pending} 次。",
    ]
    if any(r["blocker"] for r in records):
        lines += [
            "",
            "**发现阻断项，停用受影响入口。公共存储或恢复出错时暂停全部试用。**",
        ]
    saves, learning, problems = [], [], []
    for site, name in SITES.items():
        rows = [r for r in records if r["site"] == site]
        total = len(rows)
        met = sum(r["met"] for r in rows)
        once = sum(r["once"] for r in rows)
        active = [r["active_s"] for r in rows]
        elapsed = [r["total_s"] for r in rows if r["total_s"] is not None]
        repairs = [r["repair_min"] for r in rows if r["repair_min"]]
        if any(r["blocker"] for r in rows):
            flag = "阻断"
        elif total < 5 or len(elapsed) < total:
            flag = "待验证"
        elif min(met, once) * 5 < total * 4 or median(active) > 5:
            flag = "低于建议值"
        else:
            flag = "达到建议值"
        saves.append(
            [
                name,
                f"{met}/{total}",
                f"{once}/{total}",
                midpoint(active),
                midpoint(elapsed),
                total - len(elapsed),
                f"{len(repairs)} / {sum(repairs)}",
                flag,
            ]
        )

        def unique(*events, rows=rows):
            return len({r["item"] for r in rows if r["later"].intersection(events)})

        lookups = [r for r in rows if r["find"]]
        hits = sum(r["find"] == "hit" for r in lookups)
        observed = [
            r["observed_days"] for r in rows if r["got"] not in ("none", "pending")
        ]
        period = f"{min(observed)}–{max(observed)}" if observed else "—"
        learning.append(
            [
                name,
                unique("read"),
                unique("mark"),
                unique("comment", "cite"),
                unique("cite"),
                unique("offline"),
                f"{hits}/{len(lookups)}",
                midpoint(r["find_s"] for r in lookups),
                period,
            ]
        )
        problems.append(
            [
                name,
                codes(rows, "issue"),
                codes(rows, "unread_reason"),
                codes(rows, "blocker"),
            ]
        )
    lines += [""] + table(
        [
            "渠道",
            "按期望",
            "一次完成",
            "主动秒中位",
            "总秒中位",
            "待入库",
            "补救次数 / 分钟",
            "保存指标",
        ],
        saves,
    )
    lines += [""] + table(
        [
            "渠道",
            "复读",
            "划线",
            "短评或引用",
            "引用",
            "断网回查",
            "定位正确",
            "定位秒中位",
            "已观察天数",
        ],
        learning,
    )
    lines += [""] + table(["渠道", "问题", "未复读原因", "阻断项"], problems)
    lines += [
        "",
        (
            "保存率按尝试计算，待入库计入分母，最终耗时只统计已结束的尝试。"
            "复读、划线、短评、引用和断网回查按渠道内的资料编号去重。"
        ),
    ]
    missing = [
        label
        for event, label in (
            ("read", "复读"),
            ("cite", "引用"),
            ("offline", "断网回查"),
        )
        if not any(event in r["later"] for r in records)
    ]
    if missing:
        lines += ["", "尚缺实际记录的环节为" + "、".join(missing) + "。"]
    lines += [
        "",
        "保存指标仅供复盘。发布仍需核对设备、授权、常用范围、固定集、异常集和阻断项。",
    ]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(
        description="仅在本地读取试用表，向标准输出写 Markdown 汇总。"
    )
    parser.add_argument("csv")
    parser.add_argument("--baseline", help="可选，使用同一表头记录的手工基线")
    args = parser.parse_args()
    results = []
    for title, path in (("五日试用", args.csv), ("手工基线", args.baseline)):
        if path is None:
            continue
        try:
            with open(path, encoding="utf-8-sig", newline="") as stream:
                results.append(report(load(stream), title))
        except (OSError, UnicodeError, csv.Error):
            print(
                f"{title}读取失败，请检查文件、UTF-8 编码和 CSV 格式。", file=sys.stderr
            )
            return 2
        except ValueError as err:
            print(f"{title}填写有误，{err}。", file=sys.stderr)
            return 2
    print("\n\n".join(results))
    return 0


if __name__ == "__main__":
    sys.exit(main())
