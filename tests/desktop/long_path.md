# R3-29 窄窗中的长文库目录与长标题

> 下文保留开发期间的阶段构建及复现方法。[最终发布版验收](../../docs/R3_IMPLEMENTATION.zh-CN.md)与[桌面记录](../../docs/r3-evidence/desktop.json)已覆盖该流程。 最终版修复了 180 像素偏移，重开后光标仍为 (153,218)，正文采样区零像素差异。

[long_path.py](long_path.py) 复用 [X11 测试环境](x11.md)，仅写入私有 Xvfb 配套的临时文库。每次启动将窗口调整至 640×480。复测先准备一个空输出目录。

```bash
out=$(mktemp -d)
python3 -B tests/desktop/long_path.py target/release/writer \
  --xvfb /path/to/Xvfb --icd /usr/share/vulkan/icd.d/lvp_icd.json --output "$out"
(cd "$out" && sha256sum -c SHA256SUMS)
```

2026-12-15 使用默认 release `2d80e66457ee5f0a32bade44c8ecfe3d570c1e576b763d38134ae1b4d915212c`。证据位于 `artifacts/b9ca037/long_path-2d80e664/`，包含 18 项通过的检查、11 张截图和两次正常关窗。SHA256SUMS 校验通过。

- 五级中英文混合子目录，文库绝对路径 452 个 UTF-8 字节。中文、英文标题分别为 229、351 个字符。另试 16 级目录时，路径超过 1 KiB，首条 CLI 新建命令失败。不能推断任意长度目录都可用。
- 从偏好设置连续按 Tab 五次到文库路径框，Home 与 End 分别可见路径开头和末尾。全选后键入 z，Esc 取消，原目录的偏好文件未改变，两稿修订仍为 0。
- Ctrl+O 输入标题末尾的 windward，结果提供原始片段。Esc 后首键 y 仅进入中文稿。再次检索并回车，k 仅替换英文稿命中词，Ctrl+Z 还原标题。第二稿末尾输入 z 后关窗，两稿修订为 2、3。
- 重启后配置、标题栏和正文匹配，未按定位键直接输入 q，正确追加在第二稿末尾，修订为 2、4。

**光标回归检查**　脚本在编辑区识别连续的蓝色光标，排除工具栏及文字的零散彩色像素。关窗前光标左上角在 (153, 218)，重开并缩到 640×480 后在 (153, 398)。首键 q 后光标移至 (163, 398)，编辑区仅 119 个像素变化，未发生滚屏。三次均可见完整的 2×18 像素光标。重启后光标可见，滚动位置仍与关窗前相差 180 像素。对应截图为 `compact-before_restart.png`、`compact-reopened.png` 和 `compact-after_first_key.png`。

对旧包 `artifacts/b9ca037/long_path-6d73eefc.l7Dc/` 的三张同名截图回放相同检查，只有重启后尚未输入时的光标断言失败，能识别先前的回归。
