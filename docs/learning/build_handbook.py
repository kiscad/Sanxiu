# /// script
# requires-python = ">=3.10"
# dependencies = ["markdown-it-py==3.0.0"]
# ///
"""Build the offline roadmap and standalone demos from the checked-in sources."""

import os
import re
from base64 import b64encode
from functools import cache
from html import escape
from pathlib import Path
from urllib.parse import unquote, urlsplit

from markdown_it import MarkdownIt

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = ROOT / "artifacts" / "learning-plan"
FIGURES = HERE / "figures"
ICON = ROOT / "apps/writer/assets/sanxiu.svg"
CHAPTERS = {
    HERE.parent / "LEARNING_ROADMAP.zh-CN.md": ("intro", "主计划", "从读懂到会用"),
    HERE / "CAPTURE_RELEASE.zh-CN.md": ("capture-release-notes", "试用入口", "剪藏试用与进展"),
    HERE / "CAPTURE_RECOVERY.zh-CN.md": ("capture-restore-guide", "资料恢复", "资料备份与迁移"),
    HERE / "capture_trial" / "README.md": ("capture-trial", "五日记录", "五日试用与汇总"),
    HERE / "CAPTURE_PLAN.zh-CN.md": ("capture-plan", "首版开发计划", "剪藏任务 C01–C20"),
    HERE / "CAPTURE_ENGINEERING.zh-CN.md": ("capture-engineering", "工程设计", "剪藏工程设计"),
    HERE / "CAPTURE_ACCEPTANCE.zh-CN.md": ("capture-acceptance", "验收手册", "剪藏验收与试用"),
    HERE / "CAPTURE.zh-CN.md": ("capture", "原始设计", "日常剪藏与格式"),
    HERE / "RESEARCH.zh-CN.md": ("products", "附录 A　/　研究", "A　产品与采集"),
    HERE / "LEARNING.zh-CN.md": ("learn", "附录 B　/　研究", "B　学习与验证"),
    HERE / "AI.zh-CN.md": ("ai", "附录 C　/　规格", "C　导师与检索"),
    HERE / "FOUNDATIONS.zh-CN.md": ("engine", "附录 D　/　工程", "D　架构与数据"),
    FIGURES / "README.md": ("figs", "附录 E　/　设计", "E　样稿与素材"),
    HERE / "TRIAL.zh-CN.md": ("trial", "附录 F　/　试用", "F　试用记录"),
}
SECTIONS = {
    "review": "01　原始设想评审",
    "everyday": "02　后续读答",
    "design": "03　界面设计",
    "phases": "04　分期与验收",
    "backlog": "05　首批任务",
    "metrics": "06　成效与复盘",
}
DEMOS = {HERE / "capture.html": "inbox", HERE / "prototype.html": "demo"}
SCREENSHOTS = {
    "workspace-light": "当前工作区 · 浅色",
    "workspace-dark": "当前工作区 · 深色",
    "workspace-dark-immersive": "当前工作区 · 沉浸模式",
    "ridge": "后续读答样稿 · 首页远山",
}


@cache
def uri(path):
    mime = {".svg": "svg+xml", ".png": "png"}[path.suffix]
    return f"data:image/{mime};base64," + b64encode(path.read_bytes()).decode()


def bind(match, source):
    """Resolve relative Markdown links before merging chapters."""
    kind, link = match.groups()
    if link.startswith(("https://", "http://")):
        return f'href="{link}" target="_blank" rel="noopener noreferrer"'
    if link.startswith("#"):
        return match.group()
    url = urlsplit(link)
    path = (source.parent / unquote(url.path)).resolve(strict=True)
    if not path.is_relative_to(ROOT):
        raise ValueError(f"Unexpected file outside repository in {source}: {link}")
    if kind == "src":
        # The phase diagram and the phases section have distinct anchors.
        anchor = path.stem if path.suffix == ".png" else path.stem + "-diagram"
        return f'id="{anchor}" src="{uri(path)}"'
    if path in CHAPTERS:
        return f'href="#{url.fragment or CHAPTERS[path][0]}"'
    if path in DEMOS:
        return f'href="#{DEMOS[path]}"'
    if path.is_relative_to(FIGURES) or path == ICON:
        return f'href="#{path.stem}"'
    relative = os.path.relpath(path, OUT)
    if url.fragment:
        relative += "#" + url.fragment
    return (
        f'href="{escape(relative)}" title="仓库文件 · {escape(str(path.relative_to(ROOT)))}" '
        'target="_blank" rel="noopener"'
    )


def render_chapters():
    md = MarkdownIt("commonmark", {"html": True}).enable("table")
    chapters = []
    links = []
    for source, (key, label, title) in CHAPTERS.items():
        html = md.render(source.read_text(encoding="utf-8"))
        html = re.sub(
            r'(href|src)="([^"]+)"', lambda m, source=source: bind(m, source), html
        )
        html = html.replace("<table>", '<div class="overflow"><table>').replace(
            "</table>", "</table></div>"
        )
        if key == "figs":
            for stem, caption in SCREENSHOTS.items():
                data = uri(FIGURES / (stem + ".png"))
                html += f'<img id="{stem}" alt="{caption}" src="{data}">'
        chapters.append(
            f'<article id="{key}"><div class="kicker">{label}</div>{html}</article>'
        )
        if key == "products":
            links.append("<h4>延伸阅读</h4>")
        links.append(f'<a href="#{key}">{title}</a>')
        if key == "intro":
            links.extend(
                f'<a href="#{id_}">{text}</a>' for id_, text in SECTIONS.items()
            )
    return "".join(chapters), "".join(links)


def standalone(path):
    html = path.read_text(encoding="utf-8").replace(
        "../../apps/writer/assets/sanxiu.svg", uri(ICON)
    )
    if path.name == "prototype.html":
        html = html.replace("url('figures/ridge.png')", "var(--landscape)")
        html = html.replace(
            ":root{", ":root{--landscape:url('" + uri(FIGURES / "ridge.png") + "');", 1
        )
    return html


def build():
    chapters, nav = render_chapters()
    html = (HERE / "handbook.html.in").read_text(encoding="utf-8")
    html = (
        html.replace("{{icon}}", uri(ICON))
        .replace("{{nav}}", nav)
        .replace("{{chapters}}", chapters)
    )
    outputs = {}
    for source, key in DEMOS.items():
        demo = standalone(source)
        outputs[f"Sanxiu-{source.name}"] = demo
        html = html.replace("{{" + key + "}}", escape(demo, quote=True))
    ids = re.findall(r' id="([^"]+)"', html)
    missing = set(re.findall(r' href="#([^"]+)"', html)) - set(ids)
    if missing or len(ids) != len(set(ids)):
        raise ValueError(f"Check duplicated IDs and unresolved anchors: {missing}")
    outputs["Sanxiu.html"] = html
    OUT.mkdir(parents=True, exist_ok=True)
    for name, content in outputs.items():
        (OUT / name).write_text(content, encoding="utf-8")
        print((OUT / name).relative_to(ROOT))


if __name__ == "__main__":
    build()
