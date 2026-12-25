#!/bin/bash
# Bundle an already built and tested Linux dev binary. Package only named files.
set -euo pipefail
umask 022
cd -- "$(dirname -- "$0")/../../.."
out="$PWD/artifacts/capture-rc1"
name=sanxiu-capture-linux-x86_64-rc1
mkdir -p "$out"
work=$(mktemp -d "$out/.package.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
bundle=$work/$name
mkdir "$bundle"
target/release/writer --version > "$bundle/BUILD.txt"
grep -Fq 'dev · x86_64-unknown-linux-gnu · release' "$bundle/BUILD.txt"
install -m755 target/release/writer "$bundle/writer"
install -m644 extensions/capture/build/sanxiu-capture-1.0.0.zip "$bundle/"
files=(
  docs/learning/{CAPTURE,CAPTURE_RELEASE,CAPTURE_PLAN,CAPTURE_ENGINEERING,CAPTURE_ACCEPTANCE,CAPTURE_RECOVERY,TRIAL}.zh-CN.md
  docs/learning/capture_trial/{README.md,try.sh,summarize.py,template.csv,example.json}
  docs/licenses/{latex-rust/{LICENSE-MIT,NOTICE,fonts/stix-two-math/OFL.txt},mermaid-rs-renderer/LICENSE}
  extensions/capture/README.md
  extensions/capture/tests/{journey.py,journey.mjs,benchmark.py,benchmark.mjs,popup-driver.mjs}
  extensions/capture/tests/results/{README.md,journey.md,verified-toolbar.json,verified-shortcut.json,rc1-toolbar.json,rc1-shortcut.json,release-toolbar.json,release-shortcut.json,toolbar-pinned.json,shortcut-pinned.json,shortcut-busy.json,toolbar.json,baseline.json,pooled-port.json}
  crates/writer-store/src/capture/model.rs
  crates/writer-store/tests/{capture,capture_corpus,capture_scale,capture_recovery,capture_handoff}.rs
  crates/writer-io/tests/capture_exports.rs
  apps/writer/src/capture/compose.rs
  tests/desktop/{capture.py,capture_bridge.py,capture_corpus.py,capture_corpus.mjs,capture_wayland.sh,x11.py,x11.md}
  tests/fixtures/capture/{browser/articles.mjs,store/reading.json,c18/inputs.py,c18/result.json}
  artifacts/learning-plan/Sanxiu.html
)
for file in "${files[@]}"; do
    [[ -f "$file" && ! -L "$file" ]]
    install -Dm644 "$file" "$bundle/$file"
done
chmod 755 "$bundle/docs/learning/capture_trial/try.sh"
cat > "$bundle/README.md" <<'GUIDE'
# 散修 · Linux 资料收件箱 RC1

解压后在本目录打开终端，运行以下两条命令。

```sh
sha256sum -c SHA256SUMS
./docs/learning/capture_trial/try.sh
```

脚本启动独立试用库。点击「资料收件箱」，打开路线图示例，选句引用到笔记。再次运行脚本可以继续阅读。

要收藏普通网页，请打开[试用指南](docs/learning/CAPTURE_RELEASE.zh-CN.md)，按说明另装本包中的扩展。识别到 X、微博和 Substack 时仅保存链接。打开已存链接，点「补录正文与配图」即可分帖录入获准保留的内容。原件留在本机，请单独[备份和迁移](docs/learning/CAPTURE_RECOVERY.zh-CN.md)。

[离线手册](artifacts/learning-plan/Sanxiu.html)含开发计划、验收与演示。部分源码交叉引用和复跑命令需要完整仓库。五日汇总表只在本地运行。请把含个人数据的试用表放在包外。
GUIDE
(
    cd "$bundle"
    LC_ALL=C find . -type f ! -name SHA256SUMS -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS
    sha256sum --quiet -c SHA256SUMS
)
tar --sort=name --mtime='2026-12-23 00:00:00 +0800' --owner=0 --group=0 --numeric-owner -cf - -C "$work" "$name" |
    gzip -n > "$work/$name.tar.gz"
mv "$work/$name.tar.gz" "$out/"
(cd "$out" && sha256sum "$name.tar.gz" > SHA256SUMS && cat SHA256SUMS)
