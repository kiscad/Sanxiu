# B02　用一篇含 13 张表格的笔记试读文件库

[生成器](../../crates/writer-store/examples/file_library_demo.rs)只接受一个尚不存在的输出目录。它在私有临时目录用现行写队列创建[合成样本 S02](../../tests/file_library/baseline_samples.rs)，保存命名版本，添加标签和图片，提交一次修改，关闭写者，再调用公开的 `migrate`。生成器返回成功时已删除临时旧库和图片源文件。它不读取日用文库、启动配置或剪藏队列，也不会改动已有输出目录。请勿据此删除自己的旧库或备份。

## 生成并独立核验

在项目根运行以下 Bash 命令。需要 Rust 工具链和 Python 3.9 及以上版本。已缓存项目依赖时，可给 `cargo run` 加 `--offline`。每次运行使用一个新目录。

```bash
set -euo pipefail
umask 077
mkdir -p artifacts/file-library-b02
work=$(mktemp -d "$PWD/artifacts/file-library-b02/run-XXXXXXXX")
lib="$work/demo"
reader=tools/read_file_library.py
cargo run --locked -p writer-store --example file_library_demo -- "$lib" > "$work/demo-report.json"
python3 -I -S "$reader" verify "$lib"
python3 -I -S "$reader" compare "$lib" "$work/demo-report.json"
python3 -I -S "$reader" list "$lib" > "$work/list.json"
python3 -I -S "$reader" read "$lib" s-00000 > "$work/current.txt"
printf '样本目录 %s\n' "$work"
```

核验应得到 `{"assets":1,"notes":1,"versions":1}`，对账应得到 `differences` 为 0。库外报告来自这一次迁出，能用于以后检查该库有无变化。每次重新生成都会创建新的版本 ID、标签 ID 和文库身份，整库摘要可能变化。库内的 `library.sqlite` 为空保护目录。无需安装桌面应用或建立索引。

## 看看文字和表格分别在哪里

在同一个终端继续运行。按清单找到当前稿和历史稿，直接用 Python 标准库核对两份文件与独立提取的文字。

```bash
python3 -I -S - "$work" <<'PY'
import json, sys
from pathlib import Path
work = Path(sys.argv[1])
listing = json.loads((work / "list.json").read_bytes())
def load(section):
    path = listing[section][0]["file"]["path"]
    return json.loads((work / "demo" / path).read_bytes())
current, old = load("notes"), load("history")
assert current["id"] == old["id"] == "s-00000"
assert listing["history"][0]["label"] == "初稿"
assert listing["relations"]["keywords"][0]["name"] == "表格示例"
assert old["revision"] == 0 and current["revision"] == 1
assert len(old["source"].encode()) == 16352
assert (work / "current.txt").read_bytes() == current["source"].encode()
asset = listing["media"]["assets"][0]
assert asset["original_name"] == "色卡.png"
assert old["bound"] == [] and current["bound"] == [asset["sha256"]]
image = "\n![色卡](asset://" + asset["sha256"] + ".png)\n"
assert current["source"] == old["source"].replace("000000", "000001", 1) + image
assert current["objects"] == old["objects"] and len(current["objects"]) == 13
for i, obj in enumerate(current["objects"]):
    assert current["source"].encode()[obj["start"]:obj["end"]] == b"(tbl)"
    cells = obj["kind"]["Table"]["rows"][0]
    assert cells[0] == {"text": f"实值-{i:02}", "is_placeholder": False}
    assert cells[1] == {"text": "SAMPLE", "is_placeholder": True}
print("当前稿、初稿、标签、图片和 13 张表格核对通过")
PY
```

原文中的 `(tbl)` 标出表格位置。每个单元格的文字和占位标记都在同一份原稿 JSON 的 `objects` 里。只带走 `current.txt` 会丢掉这些结构。图片通过摘要引用，作为附件和正文插图共用同一份文件。

要单独带走这篇稿件，可继续执行下列命令。单篇包只含当前稿及所需资源，不含初稿。包未经加密，真实原稿可能含私密批注。更多用法见[独立阅读说明](reader.zh-CN.md)。

```bash
python3 -I -S "$reader" pack "$lib" s-00000 "$work/pack"
python3 -I -S "$reader" verify-pack "$work/pack"
python3 -I -S "$reader" extract "$work/pack/note.json" | cmp - "$work/current.txt"
```

## 本机离线试读包

本轮还生成了 `artifacts/file-library-b02/sanxiu-offline-demo.tar.gz`。内含合成文库、单篇包、库外报告、独立读取器及纯文本操作说明。归档 SHA-256 为 `94658f5dd8f9d3864c2e677d6a75a21c4ac4c8518da3e82eec61cab2e0eb5582`。在新目录解压后已禁用套接字核对整库和报告。移开 demo 后仍能核验 demo-pack，单独提取文字与整库输出逐字节一致。不同运行生成的身份和归档摘要可不同。
