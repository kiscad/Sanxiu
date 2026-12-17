# 散修 · 用多级大纲起草文章

在已有稿件的组里按 `Ctrl+N`，新稿会出现在**手动排序**的普通稿件区第一位。工具栏的加号、组菜单和命令行 `writer new-sheet --group ID` 采用相同规则。若当前按标题或日期排序，列表仍按所选规则显示。切回手动排序就能看到新稿排在置顶稿件之后。

下图是一篇短稿。开头的两段引用共用一条竖线。「走进市场」下有两个子项，「午后 · 沿河步道」的圆点带外圈，表示还有内容收在里面。底部是保存后直接显示在正文中的表格。

![散修实窗中的中文稿件《雨天的城市》](outline/workspace.png)

参见[组内置顶与编辑焦点](EDITOR.zh-CN.md)。也可以用列表写[数学公式和带语法高亮的代码](EQUATIONS.zh-CN.md)。点击圆点下方的竖线会保留直属子项，收起更深的内容。再点同一条线可恢复先前的展开状态。

## 用一分钟试一下大纲

将下面六行复制到空稿。在行首输入 `- `、`* `、`1. ` 也能开始列表，或者在 `/` 菜单中选择无序列表或有序列表。

```markdown
- Outline
  - Plan
    - Notes
    - Examples
  - Write
- Review
```

1. 点击 **Plan** 前的圆点。Notes 和 Examples 一起隐藏，Write 留在原层。再点一次恢复。圆点不会打开新页面，也没有额外的三角按钮。
2. 光标放在 **Plan** 末尾，按 `Alt+Shift+↓`。Plan 和两个子项一起移到 Write 后面。按 `Ctrl+Z` 将整个分支移回。
3. 光标放在 **Write**，按 `Ctrl+Enter` 标为待办，再按一次切到进行中。点任务状态图标可直接完成，左侧小圆点仍负责折叠。
4. 在 **Review** 末尾按 `Enter`，再按 `Tab`，输入「核对数据」。按 `Shift+Enter` 可以补一行说明，说明随这一项一起移动。

### 在有序项下混排两种列表

列表只按同一父项下的连续同级项计数。比如在第 6 项末尾按 `Enter`、`Tab`，第一个子项会从 `1.` 开始。再往下缩进一级，孙项也从 `1.` 开始。折叠、续行和代码块内部的文字都不占用序号。

- 想用圆点时，在新子项开头输入 `-` 或 `*`，再按空格。接着按 `Enter` 可以继续列圆点。
- 想恢复数字时，在圆点项开头输入 `1.` 再按空格。也可以在项目正文开头按 `/`，选择「无序列表」或「有序列表」。切换时保留任务状态和已有正文。
- 写完最后一个圆点项按两次 `Enter`，或在空项按 `Shift+Tab`，即可回到上一级并接着编号。已有文字的项目调整层级时保留原有列表类型。

[查看实窗中的三级列表和 9 到 10 的对齐效果](outline/ordered.png)。示例中第 6 项下有两个子项，第二个子项下有两个圆点。回到顶层后从第 7 项继续。

打开旧稿时，编辑器按层级显示序号，保留原文。插入、删除、缩进或移动分支时，编辑器会同步调整受影响的后续编号。按一次 `Ctrl+Z` 可连同本次改号一起撤销。

### 键盘与鼠标

| 要做的事 | 操作 | 结果 |
|---|---|---|
| 接着列一项 | 行末 `Enter` | 末级项下方新增同级项。展开的父项新增第一个子项，折叠的父项在整个分支之后新增同级项。新项不继承任务状态。 |
| 在上方插入或拆开 | 非空项开头或中间 `Enter` | 开头在原项上方插入空项。中间将右侧文字带到新项。 |
| 换行或退出列表 | `Shift+Enter` 或在空项上按 `Enter` | 前者在同一项续行。后者逐级退回，到顶层再退出列表，继续写正文。 |
| 调整层级 | `Tab` / `Shift+Tab` | 挂到上一个同级项下面，或升一级。没有上一个同级项时不会凭空增加层级。子项与续行跟随移动。 |
| 收起或展开 | `Ctrl+↑` / `Ctrl+↓` | 末级项上按 `Ctrl+↑` 收起最近的父项。点击没有子项的圆点会把光标放到该项末尾。 |
| 选择一个或多个分支 | `Alt+↑` / `Alt+↓` | 首次选中整个分支，继续按可扩到相邻同级项。反向按收缩选区，`Esc` 回到文字编辑。 |
| 移动分支 | `Alt+Shift+↑` / `Alt+Shift+↓` | 当前分支或成组选择的分支与相邻同级项交换位置。 |
| 剪贴分支 | 选中分支后用 `Ctrl+C` 或 `Ctrl+X`，在空列表项里按 `Ctrl+V` | 按目标层级重新缩进，保留相对层级和稿内对象，避免双重圆点。 |
| 合并文字 | 项目正文开头 `Backspace` | 与前一列表项合并。到折叠边界时，`Backspace` 和 `Delete` 先展开隐藏内容，以便确认。 |
| 切换任务状态 | `Ctrl+Enter` | 普通项 → 待办 `[ ]` → 进行中 `[-]` → 已完成 `[x]` → 普通项。点状态图标可完成或取消完成。 |

**拖动圆点**可以直接改变结构。将指针放到目标文字起点附近，行的上半部插到目标之前，下半部插到目标整个分支之后。向右拖入目标文字超过 18 像素，可放为第一个子项。松手前看插入线确认位置，按 `Esc` 取消。不能把父项拖进自己的子项。

**保存范围**。缩进、文字、任务状态和层级都写入稿件。折叠属于当前编辑视图，移动分支时跟随该项，不增加稿件修订号。切换稿件或重新打开应用后会展开。以上回车行为以开启智能列表续写为准。

### 本机 Logseq 对照

在隔离的本机 Logseq 2.0.4 和散修中使用上面的同一组文字。两者都用细竖线标明层级，圆点沿每一级排齐。散修默认每级横移 18 像素，保留写作行距和圆点的点击范围。窄窗中层级较深时会进一步压缩横向间距，给正文留出空间。缩进调整只影响显示，不改变文稿里的空格或制表符。下面的测量针对 100% 缩放。

| 本机 Logseq 局部 | 散修完整窗口 |
|---|---|
| [![Logseq 六项大纲](outline/logseq.png)](outline/logseq.png) | [![散修六项大纲](outline/outline.png)](outline/outline.png) |

可对照查看散修的[折叠状态](outline/fold.png)和[跨分支选区](outline/selection.png)。六个圆点实测直径均为 6 像素，两条祖先引导线连续。折叠后外圈直径 16 像素。折叠再展开，测试区域与初始画面的差异为 0 像素。

## 引用写多段

行首键入 `> ` 或从 `/` 菜单选择「引用」。写完第一段按一次 `Enter`，新段仍在同一个引用内。写完最后一段连续按两次 `Enter`，第二次会清掉刚生成的空引用标记，光标留在普通正文中。按一次 `Ctrl+Z` 可撤销退出操作。

每段在源文本中都有自己的 `> ` 标记。可直接粘贴多行文字，已有的引用标记不会重复添加。代码围栏里以 `>` 开头的示例仍是代码。引用续写独立于智能列表开关。

## 调整和编辑表格

从 `/` 菜单选择「表格」，初始为 **3 列 × 4 行**。例如要做一张 2 列 × 3 行的表，点右下角空格，分别点「行」和「列」旁的 `−`。删除作用于光标所在行或列，最小保留 1 行 1 列。`+` 在末尾追加并移到新位置。

正文和编辑窗口都会根据表头、各行文字及实际字体分配列宽。像「费用」「优先级」这样的短列占用较少空间，书名和说明会得到更多宽度。[查看五列表格的正文效果](editor/table-preview.png)。窗口较窄时，文字自动换行。所有列达到最小宽度后，可以横向滚动。

点击正文网格里的单元格，或在「〔表格〕」标记处按 `F2`，即可打开表格编辑器。窗口宽度随列数和应用窗口大小调整。点右上角「展开」可[利用整个窗口的宽度](editor/table-expanded.png)，点「还原」切回。两种尺寸下共享同一份草稿和光标位置。

[![在表格里编辑建议时间](editor/table-editor.png)](editor/table-editor.png)

| 表格编辑器中的操作 | 按键 |
|---|---|
| 在当前格内移动光标 | `←`、`→` 按字符移动，`↑`、`↓` 按显示行移动。到达边界仍留在当前格。按住 `Shift` 可选中文字 |
| 下一格 / 上一格 | `Tab` / `Shift+Tab` |
| 在表格末尾继续录入 | 在右下角最后一格按 `Tab`，追加同样列数的空行并移到新行第一格。按 `Ctrl+Z` 可撤销加行 |
| 同列下一行 / 单元格内换行 | `Enter` / `Shift+Enter` |
| 删除当前行 / 追加一行 | `Ctrl+Shift+↑` / `Ctrl+Shift+↓` |
| 删除当前列 / 追加一列 | `Ctrl+Shift+←` / `Ctrl+Shift+→` |
| 撤销 / 重做草稿修改 | `Ctrl+Z` / `Ctrl+Shift+Z` |
| 保存 / 放弃本次编辑 | `Ctrl+Enter` / `Esc` |

[查看表格里的链接](editor/table-links.png)。单元格按链接标题排版，进入该格时可编辑完整地址。在末格按一次 `Tab` 即可[从新行的第一格开始录入](editor/table-new-row.png)。

保存后，正文里一次撤销可还原这次表格编辑。`Esc` 放弃草稿，已插入的表格对象会保留。

## 验证与复跑

2026-12-16 用 Rust 1.100.1 构建 Linux release。实窗使用合成稿件和独立的临时目录，未打开个人文库或 Logseq 图谱。参见[按场景整理的检查结果、二进制与截图校验值](outline/verification.json)。

| 验证层 | 结果与覆盖 |
|---|---|
| Rust 工作区 | 常规 252 项通过。另跑真实文档转换测试 3 项和一万稿件规模测试 1 项，共 256 项。 |
| 交互回放 | `xtask` 复核 252 条测试结果、62 项自动对照。Wayland 输入法单独在桌面套件执行，不重复计数。 |
| X11 实窗 | Xvfb 与软件 Vulkan 下 15 个套件、33 个场景、358 项检查通过，采集 212 帧，65 次进程正常退出。覆盖组内置顶、焦点、段落与代码排版、分支移动与撤销、折叠、拖放拒绝与取消、引用竖线、表格编辑和重启。Fcitx5 在正文、大纲和公式后的 9 次候选窗定位均通过。 |
| 原生 Wayland 与 Xwayland | 嵌套 Sway 中分别通过 44 和 7 项检查。原生 Wayland 在 100%、125%、150%、200% 缩放下测量正文、脚注与表格的 12 个候选窗位置，各轴最大误差不超过 0.5 像素。 |

这些结果覆盖隔离的 Linux 图形会话。物理显卡、多显示器和个人桌面的全局快捷键冲突仍需按实际环境确认。X11 自动化曾在输入上下文建立前强制聚焦而触发 XIM 错误，脚本在初次启动和重启时均等待输入上下文就绪后再操作。此处未改动 GPUI 的 XIM 实现。

在仓库根目录执行以下命令。真实导出需要 Pandoc、Typst 和 PDF 读取工具。桌面测试依赖 Xvfb、xdotool、D-Bus、Pillow、Fcitx5 与拼音输入法。嵌套会话还需 Sway、grim、Xwayland。若工具或 Vulkan 驱动安装在其他位置，按本机路径调整 `--xvfb`、`--icd`、`WAYLAND_TEST_PATH` 和 `WAYLAND_TEST_ICD`。

```bash
set -e
export RUST_FONTCONFIG_DLOPEN=1
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
cargo test --locked --workspace
cargo test --locked -p writer-io -- --ignored
cargo test --release --locked -p writer-store --test r3_scale -- --ignored --nocapture
cargo build --release --locked -p writer

for suite in outline rails code_list equations elements pins quote table workflow xim appearance editor long_path typography x11
do
  python3 -B "tests/desktop/$suite.py" target/release/writer \
    --xvfb "$(command -v Xvfb)" --icd /usr/share/vulkan/icd.d/lvp_icd.json
done
WAYLAND_TEST_CANDIDATES=1 bash tests/desktop/wayland.sh target/release/writer
bash tests/desktop/xwayland.sh target/release/writer
```

每个实窗套件会输出证据目录，可在该目录运行 `sha256sum -c SHA256SUMS`。回放用 `cargo run --locked -p xtask -- replay`，再用 `cargo run --locked -p xtask -- parity --fail-on-missing --evidence <回放输出的目录>` 复核。
