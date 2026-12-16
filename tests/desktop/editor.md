# 实窗验证编辑器、连续阅读和搜索

> 下文保留开发期间的阶段构建及复现方法。[最终发布版验收](../../docs/R3_IMPLEMENTATION.zh-CN.md)与[桌面记录](../../docs/r3-evidence/desktop.json)已覆盖该流程。

[editor.py](editor.py) 使用 [X11 冒烟测试](x11.md) 的隔离环境和依赖。脚本创建临时文库、专用 Xvfb 和 D-Bus 会话。启动与关闭均走 Writer 窗口，每次读取 SQLite 中最新修订对应的检查点，比对完整正文和结构对象。任一步不符或进程异常退出即失败。默认跑四项，可追加 `--case editor`、`--case table`、`--case stream` 或 `--case find` 单跑。

```bash
out=$(mktemp -d)
python3 -B tests/desktop/editor.py target/release/writer \
  --xvfb /path/to/Xvfb --icd /usr/share/vulkan/icd.d/lvp_icd.json --output "$out"
(cd "$out" && sha256sum -c SHA256SUMS)
```

| 流程 | 2026-12-15 观测结果 |
|---|---|
| R3-08 / 09 脚注 | 双击示例脚注，Tab、Esc 未改变正文或修订。再次双击输入 xyz，确认前修订为 0，Ctrl+Enter 后修订为 1，注内内容增加 xyz。Ctrl+A、X、V 后对象计数先 0 后 1，ID 变化。再次打开副本键入 z，重启后内容、范围和新 ID 全部一致。 |
| R3-08 表格 | 斜杠菜单向下五次插入表格。ab、右、cd、Tab 后修订保持 3。Ctrl+Enter 后前两格为 ab、cd。Ctrl+Z 还原到初始表格，Ctrl+Shift+Z 重做，重启检查修订 6。 |
| R3-03 跨稿 | first 末尾交替用右左、下上往返 100 次。对全部 200 次方向键逐次复查 workspace_state 的活动 ID。输入 x、关窗重启，两稿分别为 firstx 和 second，修订分别为 1 和 0。 |
| R3-26 查找 | Ctrl+H 查 road，Tab 输入 path，Ctrl+Enter 仅替换第一篇三处匹配。Esc、Ctrl+Z 一次还原。Ctrl+O 输入 road，通过下键、Enter 打开第二篇命中并输入 x。重启检查两篇全文。 |

本轮使用 Xvfb 1600×1000×24、1360×840 窗口、Mesa llvmpipe、默认主题及系统字体。二进制 SHA-256 为 `e70d0081bf3713ca6bac5db15eb07b3178fb06893025af865ac1f347ba0128fb`。共 27 项记录、12 张截图、8 次正常退出。本机证据位于 `artifacts/b9ca037/editor-e70d0081/`，由 Git 忽略。主题或布局变化可能影响脚注徽标的颜色定位。该环境使用 XTest 合成键鼠事件，另见 [Wayland 与输入法验证](wayland.md) 及 [万稿桌面延迟实测](scale.md)。
