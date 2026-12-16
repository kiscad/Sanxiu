# R3-29 中文、高对比度和纯键盘操作

> 下文保留开发期间的阶段构建及复现方法。[最终发布版验收](../../docs/R3_IMPLEMENTATION.zh-CN.md)与[桌面记录](../../docs/r3-evidence/desktop.json)已覆盖该流程。

[appearance.py](appearance.py) 复用 [X11 验证环境](x11.md)。它从临时测试文库读取偏好和正文，按真实键盘路径切换选项，关窗后重开同一测试文库。依赖与 X11 冒烟测试一致。

```bash
out=$(mktemp -d)
python3 -B tests/desktop/appearance.py target/release/writer \
  --xvfb /path/to/Xvfb --icd /usr/share/vulkan/icd.d/lvp_icd.json --output "$out"
(cd "$out" && sha256sum -c SHA256SUMS)
```

2026-12-15 使用 release 构建 `eec266fce15c6bbc6cc0b66a32a0435efb37a9e57af98b05259fc8676c1516f0`，Xvfb 1600×1000×24，窗口 1360×840。共通过 23 项检查、12 张截图哈希校验和 2 次正常关窗。原始证据在本机 `artifacts/b9ca037/appearance-eec266fc/`，由 Git 忽略。

| 操作 | 观察 |
|---|---|
| F10、↑ 三次、Enter | 偏好只改变 chinese。文库侧栏和底部标记栏分别有 3,116 和 2,260 个像素发生明显变化。人工核对收件箱、稿件列表、标记栏和偏好设置显示中文 |
| F10、↑ 两次、Enter | 只增加 high_contrast 开关。分隔线、标题标记等区域加深，采样区 5,244 个像素发生明显变化 |
| Ctrl+, 后两次 Ctrl+Tab，再按 Ctrl+Shift+Tab | 打开通用偏好，进入字体与主题、Markdown 与编辑器，再回到相同字体页 |
| Esc、F12、Esc、Ctrl+End、x | 诊断窗口正确开关，进入与退出弹窗未修改正文。重新输入只产生一笔修订 |
| Ctrl+W、重启、反向切换两项偏好 | 中文、高对比及新增正文均保留。重启前后侧栏与标记栏一致，关闭两项后侧栏恢复初始英文 |

“明显变化”指先计算 RGB 逐通道差值绝对值，再换算为灰度，差值达到 24。比较时排除正文光标和字数变化。截图能验证界面有响应，不能证明所有文本都符合无障碍对比度标准，或读屏器能完整朗读与操作。
