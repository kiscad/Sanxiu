# T21　平铺窗口与长路径

2026-12-22 在 Ubuntu 24.04.5 的隔离 Xvfb、D-Bus 和软件 Vulkan 环境验证。受测程序来自 `bdd05ea`，构建 `affc2163881cf3a20a5d`，测试脚本修订为 `f261a3f`。对照[修复前的裁切](../research/readiness/tiles-ssh-400-640.png)和[本轮报告](tiles/report.json)。报告保留 81 张截图的文件名和散列，下表选取七张存档。所有文库、测试账号和路径均为临时生成。

| 窗口尺寸 | 复核内容 |
| --- | --- |
| 400 × 324 | [英文 SSH 入口](tiles/english-ssh-400.png)、[中文加入和创建](tiles/chinese-ssh-400-end.png)、[备份操作](tiles/chinese-backup-400.png)、[导出路径尾部](tiles/english-export-400-end.png)、[确认与取消合并](tiles/mixed-confirm-at-400.png) |
| 640 × 394 | [中文设置和多行配置路径](tiles/chinese-prefs-640.png) |
| 900 × 480 | [英文同步面板](tiles/english-ssh-900.png) |

- 中英文分别切换通用、字体、Markdown、SSH、备份和导出，检查三个尺寸下的窗口四边。在窄窗口用 Page Down 或滚轮到达下方选项，单独滚动导出路径直至显示文件名。仅预览时没有写出文件。按回车导出后，只有一篇 Markdown，内容与原文一致。关闭弹窗后再输入并核对落盘正文。
- 两个独立文库离线各改两篇笔记。在三个尺寸下检查冲突与确认面板，在 400 × 324 先点取消，核对本机两篇原稿与远端版本数不变。重新点确认，一篇选本机、一篇选远端，另一台重开后收到相同内容，仓库只新增一个合并版本。
- [长路径与焦点测试](../../tests/desktop/long_path.py)另外检查取消改目录、搜索定位、撤销、重开光标和第一键输入。应用能继续使用原文库。

## 复跑

使用可信的 Linux 构建。需要 Xvfb、xdotool、D-Bus、Python 的 Pillow 模块和可用的 Vulkan 驱动。两个脚本均可传入 `--xvfb` 与 `--icd`。脚本使用独立环境和模拟远端。

```bash
python3 -B tests/desktop/tiles.py "$writer"
python3 -B tests/desktop/long_path.py "$writer"
```

截图检查可以发现边缘裁切和无法滚动的回归。真实字体、GPU、分数缩放及多屏焦点仍按[设备验收流程](device-trials.zh-CN.md)复核。
