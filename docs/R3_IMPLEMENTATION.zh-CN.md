# Writer 第三轮改进交付与验收

2026-12-15 · Linux x86_64 · Rust 1.100.1 · GPUI / gpui-kit · 基于 `b9ca037` 的工作树

本轮按[第三轮审查的 30 项清单](REVIEW_R3.zh-CN.md#jobs)实施。最影响写作安全的几条路径现在有独立验收。合并后连打两个字，再打开仍能读到两个字。过滤后导出没有夹进隐藏稿。右窗删除、素材切换和导出都跟随当前目标。写失败时可以重试或另存恢复副本。关窗、切库、备份和导出会等待写入确认。

**先看效果**　[约 7 秒的实窗录屏](r3-evidence/writing.webm)展示中文界面下的快开、写作模式、查找替换和撤销。停止录制后另用 SQLite 核对重开结果。另有[写作界面](r3-evidence/writing-restored.png)、[脚注内中文候选](r3-evidence/foot-1.5-pre.png)和[窄窗恢复](r3-evidence/compact-reopened.png)。全部使用合成内容。

**验收范围**　30 项都有实现与通过的自动化断言。集成测试覆盖保存及恢复，独立窗口补测可见性、输入法、键鼠与重启。没有同版 Mac 对照、物理显示器及显卡或 Orca 人工走查证据。文末逐项列出这些边界。原审查与其中的待验状态保留用于比较。

## 使用入口

在项目根目录运行 `target/release/writer`。建议初次体验单独指定测试目录，下面的命令不会打开日常文库。

```bash
demo=$(mktemp -d)
WRITER_DATA_DIR="$demo" XDG_CONFIG_HOME="$demo/config" target/release/writer
```

| 任务 | 按键与行为 |
|---|---|
| 新稿与查找 | Ctrl+N 后直接输入。Ctrl+L 在当前范围过滤。Ctrl+O 快开，Ctrl+Tab 切换范围，Enter 打开命中。Ctrl+F 查找、Ctrl+H 替换，Ctrl+G 找下一处。Ctrl+[ 和 Ctrl+] 返回或前进 |
| 对象与多窗 | 双击脚注或打开表格，Ctrl+Enter 确认，Esc 取消。Ctrl+Alt+3 切换分屏，Ctrl+3 回到主编辑器。Ctrl+Shift+B 在目标稿分断。Ctrl+4 切换仪表板 |
| 写作与外观 | Ctrl+. 进入写作模式，Esc 退出。F10 打开操作菜单，可切换中文和高对比度。Ctrl+, 进入偏好，Ctrl+Tab 切页 |
| 交付与排错 | Ctrl+6 导出，核对顺序、稿数和预览后保存。F12 查看只读诊断。Ctrl+W 走保存检查，有未确认的对象草稿时先确认或取消 |

`WRITER_DATA_DIR` 优先于已保存的文库位置。未指定位置时识别 XDG 数据目录下的旧 `writer` 和新 `ulysses-rust`。仅发现旧库时沿用原位置，两库并存且没有明确选择时展示候选，选择前不会自动合并。切库后设置、导航和异步回调按库隔离。若使用真实文库，升级前仍建议保留一份独立备份。

## 按编号查实现与断言

[结果索引](r3-evidence/results.jsonl)保留每项优先级、依赖、旧编号、验收条件、原探针结果及本轮测试名。[测试选择器](../tests/parity/r3.jsonl)含 146 个引用，对应 132 个不同测试。一个测试可以覆盖多项，测试只能证明所列断言。用 `cargo run --locked -p xtask -- replay --case R3-01` 可单项重放，其余编号同理。

### P0 · 写入安全、焦点、对象和成品

| 编号 | 改动与代码入口 | 可复核的结果 |
|---|---|---|
| R3-01 | [保存协调](../apps/writer/src/saving.rs)逐笔保留事务及回执，[写入队列](../crates/writer-store/src/writer_queue.rs)阻断同稿失败后的依赖写入，重试复用原事务 ID | 模拟磁盘满、批内失败及第二连接持锁。恢复后每笔只生效一次，备份和导出包含新字。实窗验证锁超时、重试、立即关窗再开 |
| R3-02 | [合并事务](../crates/writer-store/src/writer_queue.rs)先校验成员和版本，成功后同 ID 也换入新快照 | `aa` 与 `bb` 合并后按 Home、x、y，重开得到 `xyaa\n\nbb`。第三稿跨组或版本过期则整批回滚 |
| R3-03 | [编辑器](../crates/writer-ui/src/editor_element.rs)在本次视图更新完成后再请求跨稿，工作区复核目标 | 实窗往返 100 次，逐键核对 200 个目标。最后的 x 只进入第一稿 |
| R3-04 | [列表](../apps/writer/src/library_view.rs)用当前有序可见 ID 计算连选、取消与拖排，导出复核接合成员 | `redapple / secret / redwood` 筛 red 后选两端，文件恰为 17 字节，隐藏稿未出现 |
| R3-05 | [命令与焦点](../apps/writer/src/commands.rs)解析窗格目标、列表多选及右击目标，结构操作复核版本 | 右窗删稿、切素材和导出只作用于指定稿。切回左窗后分断命中左稿 |
| R3-06 | [弹层](../apps/writer/src/commands.rs)接收焦点，限制快捷键，按层退出后恢复先前控件 | 偏好打开时打字、粘贴及删稿不能修改正文。导出面板输入不穿透，Esc 后首键落到原稿 |
| R3-07 | [启动选择](../apps/writer/src/startup.rs)与[切库](../apps/writer/src/vault.rs)隔离目标和未提交编辑，保护未知版本偏好 | 旧库 12 篇可见。相同稿 ID 的两库同周期切换不串写，旧延迟任务不改新库，指针写入失败可见 |
| R3-08 | [输入会话](../crates/writer-ui/src/editor_session.rs)区分正文和子文档的选区、预编辑和本地撤销，布局后按需刷新 XIM 插入点 | `A¦BC` 组合输入后得到 `A你BC`。脚注 Tab 或取消不改父稿，表格前两格可独立提交。X11 和 Wayland 另测真实 Fcitx5 |
| R3-09 | [编辑事务](../crates/writer-core/src/transaction.rs)校验字素边界与逆操作，结构剪贴板按来源和内容恢复对象 | 脚注剪切粘贴后有独立 ID 且可继续编辑。退格不吞邻接对象，组合音标和 ZWJ 可撤销与重做 |
| R3-10 | [导航](../apps/writer/src/navigation.rs)和列表重算有效选择。空态解绑已删除稿 | 删除活动组、切空废纸篓和全库清空不会留下旧编辑目标。重启空库不再播种 |
| R3-11 | [编辑会话](../crates/writer-ui/src/editor_session.rs)按多步编辑顺序映射对侧锚点，结构变更刷新分屏及邻稿 | 加粗后插字得到 `**abXcd**`。对侧删注后旧选区可安全处理，分断后两窗与稿件流一致 |
| R3-12 | [成稿结构](../crates/writer-io/src/document.rs)递归处理正文、脚注和表格，隔离代码字面量 | 嵌套内评不出现在 Final，代码围栏里的 `(toc)` 保留。对原稿、草稿和多种成品分别断言 |
| R3-13 | [存储操作](../crates/writer-store/src/m04_ops.rs)与写队列区分移动、复制和历史重建，处理存活对象身份冲突 | 模板副本、合并后放回的稿件、分断后从版本恢复的稿件都能继续保存 |
| R3-14 | [备份](../crates/writer-store/src/backup.rs)先在临时目录验证检查点与附件，再发布和轮换。仓库与队列检查写权限 | 损坏资源、坏检查点不覆盖最后可用备份。高版本库和归档内容的写入反例被拒绝 |
| R3-15 | [转换与发布](../crates/writer-io/src/publish.rs)区分可见文字和后端语法，CLI 只读取目标及依赖 | PDF 保留 `//`、`<Tag>`、`@home`、`]`。缺 ID 退出 1 且 stdout 为空，无关损坏前后 GOOD 均为 6 字节，损坏的接合依赖不会产生半份文件 |
| R3-16 | [项目与外部目录](../apps/writer/src/projects.rs)原子创建、映射嵌套项目、后台重新扫描，导入确认前复查文件 | 模板写失败不留下空项目，复制后能打开嵌套稿。磁盘内容变化时可选新版或先前快照。外部文件采用导入副本和重新扫描 |

### P1 · 阅读、写作和交付

| 编号 | 改动与代码入口 | 可复核的结果 |
|---|---|---|
| R3-17 | [邻稿和滚动布局](../crates/writer-ui/src/editor_element.rs)复用字形几何，导航保存选区与滚动位置。合成器先分配大窗时暂留被截短的原滚动距离 | 点击邻稿中部后就地输入，快开末稿可见。640×480 长标题样例重启后光标保持在 (153,218)，正文采样区零像素变化。首键 q 后移至 (163,218) |
| R3-18 | [列表与树](../apps/writer/src/library_view.rs)管理新稿焦点、摘要行数、可见范围、多选与手动拖排 | 新稿直接输入和粘贴后能重开。筛选中拖动不连续选区，隐藏位置保持，撤销回到原顺序。默认两行摘要，可调 0–4 行 |
| R3-19 | [顶栏](../apps/writer/src/toolbar.rs)和[工作区](../apps/writer/src/main.rs)按可用宽度调整工具、分隔和栏位。写作模式保存进入前的布局 | 1360×840、1024×768、880×620、640×480 再恢复。核对窗口按钮、窄窗面板访问、边缘唤出和退出写作模式 |
| R3-20 | [字体](../apps/writer/src/fonts.rs)、[偏好](../apps/writer/src/preferences_view.rs)和段落排版同步到分屏。编辑器使用实际行距、Tab 宽度与续行选项 | 字号 16.5 px，三档行高系数 1.4、1.6、1.8，实窗取前 11 行，行距分别 23、26、30 px。另测新副窗和键盘开关 |
| R3-21 | 折叠按块身份区分同名标题，跨块格式逐块保留前缀。子编辑草稿处理局部撤销及嵌套对象 | 同名标题可独立折叠，跨段加粗保留标题、列表和脚注身份。注释、脚注、链接、表格有取消或再编辑断言 |
| R3-22 | [写入队列](../crates/writer-store/src/writer_queue.rs)将手动排序、接合成员与连续分断放在事务中处理 | 两张独立稿可接合。分断后原后继排在两半之后，重复分断扩展原链。筛选下导出不携带隐藏成员 |
| R3-23 | [仪表板](../apps/writer/src/dashboard.rs)从当前窗格读取稿件、目标和关键词，按锚点跳到大纲或附件 | 右稿目标只改右稿，关键词可移除及撤销。重复标题的跳转位置可区分，旧建议重新核验片段 |
| R3-24 | [交付面板](../apps/writer/src/delivery.rs)锁定范围、版本和格式，异步预览只采用最新请求。保存使用已预览的字节 | ULSS 示例可读，错误定位到输入。临时文件校验后发布，同名文件不覆盖。Book 纸型、原生脚注、公式、表格见下方样例 |
| R3-25 | [库查询](../crates/writer-store/src/library.rs)增量更新摘要和索引。[导航](../apps/writer/src/navigation.rs)限制邻稿读取，在后台查询并按库代次和请求序号拒绝旧结果 | 万稿库只编辑一稿，检测摘要与邻稿读取量。快开按查询和范围复用本次对话已完成的页，关窗、保存或换库后失效。[性能记录](../tests/desktop/scale.md) |
| R3-26 | [查找](../apps/writer/src/find.rs)分组过滤、全库快开和文内替换。范围包括全文、标题和关键词，结果带路径与上下文 | 12 稿末段的 road 均可查到，标题范围独立。注内定位和跨字段替换可撤销。实窗替换 3 处再撤销，关闭面板后清除旧提示，另一稿不变 |
| R3-27 | [历史](../apps/writer/src/history.rs)展示版本信息和 Unicode 差异，恢复前核验当前修订，支持备份副本 | 恢复后可回退。副本找回缺失资源且能独立编辑。不可写目的地、损坏快照和过期对比均保留原件 |
| R3-28 | [xtask](../xtask/src/evidence.rs)区分清单校验、实际重放和产物复核，绑定源码与测试摘要 | 32 项原自动条目和 30 项 R3 条目有断言结果。纯测试进程将桌面专项显示为 `not_run`，独立桌面记录见下文 |

### P2 · Linux 与可维护性

| 编号 | 改动与代码入口 | 可复核的结果 |
|---|---|---|
| R3-29 | 工作区支持中英文、键盘导航、高对比度和辅助技术的角色与名称。长路径输入框可水平滚动 | 纯键盘切换并重启。验证中英 229、351 字符标题和 452 字节混合路径，Home/End 可达两端，Esc 取消不改原路径。读屏实际播报仍待验证 |
| R3-30 | 工作区拆出命令、导航、保存、文库、项目、列表、查找、历史、交付、仪表板、外观与[诊断](../apps/writer/src/diagnostics.rs) | F12 只读查看最近 128 条内存事件。含相对时刻、库代次、窗格、修订、加盐后的稿件和事务标识。诊断接口不接收正文、搜索词和绝对路径 |

## 验收结果和文件

### 可重放测试

- [运行清单](r3-evidence/run.json)对应基线 `b9ca037` 加工作树改动。源码摘要以 `ec612e5b` 开头，release 可执行文件 SHA-256 为 `694f14a13ec0300aa230b489b0c38822cecbac82264e9c644ffb9d6d527c5110`。两种摘要用途不同，工作树改动尚未提交。
- [测试轨迹](r3-evidence/trace.json)记录 179 个通过、2 个默认忽略。原 47 个通过项均按名字核对。默认忽略的两个测试分别用真实转换器和万稿 release 环境另跑，通过状态见[专项记录](r3-evidence/extra.txt)。格式检查、默认及全特性 Clippy 均通过。
- [独立探针](r3-evidence/probes.txt)在工作树副本注入旧验收代码，正向结果从 3/55 到 55/55。工作区 30、编辑器 11、存储 9、成稿 4、真实 PDF 1。工作区日志还会包含 60 个当前应用测试，未重复计数。两个原本以重现故障为成功的观察例改由正向回归覆盖，分别检查失败链和读屏障。
- `writing_filter_glue_split_export_restore_and_reopen` 使用同一个临时文库串联中文长稿、脚注、表格、分屏改稿、过滤、接合分断、交付、备份、恢复和重开。它走 GPUI 测试工作区。下面的桌面验证按任务拆开，每组使用自己的临时文库。
- [成品回读](r3-evidence/outputs.txt)使用 Typst 0.13.1、Pandoc 3.6.4 和 Poppler 24.02.0。8 组输入各生成 PDF、DOCX、EPUB，另检查 HTML 结果。`zip failed entry None` 表示 Python `testzip()` 未发现 CRC 失败项。Book PDF 为 432×648 pt。DOCX 的脚注样例含原生引用和公式节点，表格样例含表格节点。可直接查看[脚注 PDF](r3-evidence/foot.pdf)、[对应 DOCX](r3-evidence/foot.docx)、[表格 EPUB](r3-evidence/table.epub)、[符号 PDF](r3-evidence/punct.pdf)。

### 窗口和输入法

使用独立 HOME、XDG、D-Bus、临时 SQLite 库、Xvfb 和 Mesa llvmpipe。X11 共 153 个检查点、101 张截图、35 次正常退出。Wayland 与 XWayland 另留 45 和 7 张截图。脚本通过系统键鼠事件操作 Writer 实窗，然后核对截图、进程退出和数据库。完整目录、脚本摘要、进程与检查项见[实窗索引](r3-evidence/desktop.json)，原始目录在本机 `artifacts/b9ca037/` 下。各脚本的单独说明保留了开发中间版本，以下以 `694f14a1` 为准。

| 环境 | 验证结果 | 复现入口 |
|---|---|---|
| X11 键鼠 | 合并、过滤、四档窗口、历史与恢复共 23 项。关窗、锁超时重试、拖排、窄窗和分屏 28 项。脚注、表格、跨稿、查找 27 项 | [x11.py](../tests/desktop/x11.py) · [workflow.py](../tests/desktop/workflow.py) · [editor.py](../tests/desktop/editor.py) |
| X11 外观和文字 | 中文、高对比、偏好及键盘 23 项，三档行距 7 项，长路径重启 18 项，录屏含 10 个检查点 | [appearance.py](../tests/desktop/appearance.py) · [typography.py](../tests/desktop/typography.py) · [long_path.py](../tests/desktop/long_path.py) · [record.py](../tests/desktop/record.py) |
| X11 + Fcitx5 XIM | 17 个检查点，正文不同位置、脚注、表格四次候选窗靠近对应光标。预编辑取消不落盘，确认后重启可读。重开时先发 End 建立输入上下文，再用 Fcitx5 切换拼音 | [xim.py](../tests/desktop/xim.py) |
| 原生 Wayland 客户端 + Fcitx5 | 嵌套 Sway 1.10.1 禁用 XWayland，44 次数据库核对。正文、脚注和表格分别轮换 125%、150%、200%、100%。[12 处坐标](r3-evidence/candidates.tsv)与协议推导值每轴最大偏差 0.5 物理像素 | [wayland.sh](../tests/desktop/wayland.sh) · [candidates.py](../tests/desktop/candidates.py) |
| XWayland | 嵌套 Sway，Xwayland 23.2.6 使用 `-shm` 模式，7 次数据库检查和 11 次焦点、隔离检查。最后一键后立即关窗，再打开仍是第 7 次修订 | [xwayland.sh](../tests/desktop/xwayland.sh) |

### 万稿库成本

[逐键样本](../tests/desktop/scale.csv)和[帧耗时直方图](../tests/desktop/frames.csv)来自另一个启用 `frame-metrics` 的 release 构建，默认版本没有这项采样开销。每篇 1,024 字节中英混排，单组 10,000 篇。1,000 次键入只更新一稿，落盘正文与输入序列一致。输入阶段读了 **1** 条摘要，未批量加载邻稿。快开测试在同一对话框循环替换数字 1–9，加上空查询，实际请求 **10** 次。前两行是首次事件之后的 p95，最后一行来自帧计数器。

| 观测 | 本轮 | R3 建议预算 |
|---|---:|---:|
| 按键至正文区域像素变化 | 20.141 ms | 33 ms |
| 改查询至出现不同的首条选中结果 | 50.196 ms | 100 ms |
| 输入期间 GPUI 工作耗时（有刷新信号的样本） | 2.519 ms | 8 ms |

[性能说明](../tests/desktop/scale.md)给出首样、长尾、RSS、读量、丢失帧信号和采集条件。硬件显示器端到端延迟仍需另测。搜索包含缓存命中，本次未测试连续 100 个不同的新查询。另有[存储层基准](../tests/parity/README.md)，万稿下单篇摘要中位数 0.208 ms、四篇邻稿 0.376 ms，不能与按键到可见的耗时相加。

## 旧场景复核与待验范围

下表对应[旧版逐步回放](UI_UX_REVIEW.zh-CN.md#accept)。[旧编号对照表](r3-evidence/legacy.jsonl)关联 81 项旧需求。后续开发可以从旧编号查到本轮负责的 R3 编号及测试。右栏保留尚未覆盖的步骤，不据此推断未实现或已通过。

| 场景 | 这次有证据的部分 | 仍待独立检查 |
|---|---|---|
| Q01 | 空库不复种、新稿首键、删组清空、放回、重开 | 从全新桌面引导贯穿整个流程 |
| Q02 | 四档窗口、活动窗格、弹层恢复与失焦 | 每次移焦后的四栏矩形及强弱选色比对 |
| Q03 | 写作模式、边缘唤出、恢复、主题和行距 | 暗壳浅纸、段聚焦和固定滚动的组合录屏 |
| Q04 | 异稿命令目标、同稿同步、对侧删注、分断、窄窗 | 上下排布、交换再关闭等全组合与 Mac 对照 |
| Q05 | 两种协议下的脚注输入、预编辑、取消、剪贴板及重启 | 跨应用结构互操作和多屏边缘候选避让 |
| Q06 | 内链跳转、链接草稿取消、复制与导航历史 | 重名目标改名、断链提示的整段实窗回放 |
| Q07 | 非连续拖排、隐藏稿位置、撤销和重启 | 拖影与插入线的逐帧量测 |
| Q08 | 多稿接合、再分断、原子合并、50/51 上限模型 | 实窗日期排序来回切换与整链撤销 |
| Q09 | 项目原子创建、嵌套复制、归档拒写 | 模板拖入及所有层级重开实窗序列 |
| Q10 | 全文与标题范围、脚注定位、替换撤销、快开和新查询失效 | 所有快捷键和完整返回路径的同版 Mac 比对 |
| Q11 | 目标、关键词撤销、大纲及附件跳转、过期建议拒绝 | 真实校对服务及导入图片的全流程 |
| Q12 | 脚注表格实输、公式和图片相关导出、跨块格式和撤销 | 每类对象八阶段的完整截图和拖出交互 |
| Q13 | 有序多选、最新预览、保存字节和后端文档结构、模拟发布测试 | 真实站点投递、各阅读器翻页与多页排版人工审阅 |
| Q14 | 锁竞争、损坏拒绝、备份副本独立编辑、历史回退与重启 | 物理掉电与可移动介质拔出 |
| Q15 | 外部文件更新与删除、锁定及深链测试、键盘和辅助树 | 系统文件关联、Orca 实际播报、跨显示器和多桌面环境 |
| Q16 | 万稿输入、查询、读取次数、峰值内存和分阶段帧直方图 | 硬件 GPU、冷热页缓存隔离、持续滚动、订阅释放和预览负载 |

**已知限制**　X11 重启后未发送任何按键时，外部 `fcitx5-remote` 可能还读不到新输入上下文。超长路径测试的五级目录通过，另一次超过 1 KiB 的路径在 CLI 新建阶段失败。XWayland 默认渲染路径在此嵌套环境启动失败，本轮只验证了共享内存模式。测试未连接用户的真实文库，也没有向外部站点投递内容。

## 怎样复跑

在仓库根目录、完整 Git 工作树中执行。`--evidence` 校验会检查当前提交和源码摘要。后续提交产生新摘要时应保留旧证据并生成新目录。清单静态通过不能替代实际执行。

```bash
export CARGO_PROFILE_DEV_DEBUG=0 RUST_FONTCONFIG_DLOPEN=1
cargo fmt --all --check
git diff --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace
cargo test --locked -p writer-io --test r3_delivery -- --include-ignored
cargo test --locked --release -p writer-store --test r3_scale -- --ignored --nocapture
cargo run --locked -p xtask -- replay
cargo run --locked -p xtask -- parity --fail-on-missing --evidence docs/r3-evidence
(cd docs/r3-evidence && sha256sum -c SHA256SUMS)
cargo build --locked --release -p writer
```

独立探针依赖审查时的本地 `docs/review-r3/probes` 目录。它按原有忽略规则留在本机，仓库内的 Rust 回归和 xtask 测试不依赖该目录。原始 24 份输出留在本机 `artifacts/b9ca037/review-ec612e5b/samples/`。

```bash
CARGO_TARGET_DIR="$PWD/target" R3_OUTPUTS=1 bash tests/parity/review-worktree.sh
bash docs/review-r3/probes/cli-check.sh "$PWD/target/release/writer"
```

桌面验证需具备 [X11](../tests/desktop/x11.md) 和 [Wayland](../tests/desktop/wayland.md) 所列组件。录制另需 GStreamer、ximagesrc、VP8 和 WebM，输入法使用 Fcitx5 拼音。每组脚本自动创建私有显示环境。在软件渲染环境可给 X11 脚本追加 `--icd /usr/share/vulkan/icd.d/lvp_icd.json`。缩放候选测量方法详见[候选窗说明](../tests/desktop/candidates.md)。

```bash
set -e
for test_name in x11 workflow editor appearance typography long_path record xim
do
    out=$(mktemp -d)
    python3 -B "tests/desktop/$test_name.py" target/release/writer --output "$out"
    (cd "$out" && sha256sum -c SHA256SUMS)
done
WAYLAND_TEST_CANDIDATES=1 bash tests/desktop/wayland.sh target/release/writer
bash tests/desktop/xwayland.sh target/release/writer
```
