# Linux 回归与桌面取证

[历史清单](manifest.jsonl)保留 33 项原始声明。其 `linux` 字段是历史记录。[R3 清单](r3.jsonl)把 30 项工作对应到可执行断言。一个断言可能验证多项要求。单测通过只说明对应断言成功，界面观感、整套需求及 Mac 一致性要逐项补证。

## 自动验收

从含完整 Git 信息的仓库根目录执行。运行前关闭对源码和测试的修改。

```bash
export CARGO_PROFILE_DEV_DEBUG=0 RUST_FONTCONFIG_DLOPEN=1
cargo run --locked -p xtask -- parity --fail-on-missing
cargo run --locked -p xtask -- replay --case T08
cargo run --locked -p xtask -- replay --case R3-27
cargo run --locked -p xtask -- replay
```

第一条仅校验清单结构。其余命令按选择器或整个工作区执行测试。临时 HOME、TMPDIR 与 XDG 目录在独立测试目录中，进程不连接用户显示、桌面总线或实际文库。Cargo 和 rustup 复用本机安装。控制台的 `evidence` 行给出证据目录。选择最后一次完整重放的目录再验证。

```bash
read -r -p '本次 evidence 路径 ' evidence
cargo run --locked -p xtask -- parity --fail-on-missing --evidence "$evidence"
```

* `artifacts/<短提交号>/parity-<时间戳>/run.json` 记录提交、源码和清单摘要、编译器、系统架构、命令、耗时、对应断言与结果。工作树可以有未提交改动，源码摘要包含未忽略的新增代码。改动源码、测试或工具后重新执行。
* `trace.json` 只存 Rust 测试名称及结果。验证会重新计算摘要与每个用例的状态。缺项、失败、重名歧义和已忽略的必测项均不通过。验证部分重放时去掉 `--fail-on-missing`。使用未命中的筛选条件会失败。
* `T02_manual_desktop` 保留 `not_run`。用例映射不宣称覆盖受控显示器、真实输入法或手动验收。原始控制台输出不存入证据。哈希用于复查本机产物的一致性，并无第三方签名。
* 需要真实转换器的交付验收另跑下方命令，缺少 Typst、Pandoc 或 Poppler 工具时保留待验。

```bash
cargo test --locked -p writer-io --test r3_delivery -- --ignored
```

## 读取成本

```bash
set -o pipefail
cargo test --release --locked -p writer-store --test r3_scale -- --ignored --nocapture | tee /tmp/writer-scale.log
awk -F, '/^R3 scale,(header|sample),/{sub(/^R3 scale,[^,]*,/,"");print}' /tmp/writer-scale.log > /tmp/writer-scale.csv
```

[本轮原始数据](scale.csv)采自 Linux x86_64、Intel i5-12400、rustc 1.100.1。单个 SQLite WAL 临时文库，每篇 1,024 字节中英混排，每种规模预热一次后五次取中位数，单位毫秒。全量路径和限量路径使用同一构建，读取同一批数据。每轮断言候选与全量排序前 50 名一致、单篇摘要等于列表项、实际邻稿数不超过 4。

| 稿数 | 树、项目和全组摘要 | 全量连续正文 | 全量快开排序 | 至多 4 篇邻稿 | 单篇摘要 | 快开前 50 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.550 | 0.000 | 0.198 | 0.000 | 0.163 | 0.272 |
| 201 | 0.890 | 3.421 | 3.547 | 0.236 | 0.180 | 0.565 |
| 1,000 | 2.149 | 17.323 | 16.835 | 0.287 | 0.191 | 1.218 |
| 10,000 | 16.399 | 174.046 | 176.983 | 0.376 | 0.208 | 7.861 |

万稿库另做 100 次热查询，依次轮换高频中文、英文、唯一标题、单字。前 50 个结果的 API 返回耗时 p95 为 14.100 ms。数据库按预计算的大小写折叠文本做子串匹配，仍会扫描索引正文。基准不含 GPUI 排版、GPU 呈现、输入法延迟、冷启动或后台队列等待。

## 真实桌面矩阵

[本次交付记录](../../docs/R3_IMPLEMENTATION.zh-CN.md)列出最终构建的独立实窗、输入法与录屏结果。下表的状态只反映不连接桌面的 xtask。外部原始探针如在本地可用，执行下列命令即可检查未提交的新模块。源码副本包含工作区目录，原始探针不会写回源文件。原始包按仓库忽略规则留在本地。

```bash
CARGO_TARGET_DIR="$PWD/target" R3_OUTPUTS=1 bash tests/parity/review-worktree.sh
```


每次在独立临时文库使用合成数据，记录提交和工作树摘要、窗口协议、桌面、显卡、输入法、字体、语言、分辨率、缩放、样例、操作、预期、首次差异与重启核对。保留初始、操作中、恢复后三份截图和实际测量。按平台分别保存记录和相对路径，正文、搜索内容、个人路径不得进入自动诊断。

| 环境 | 最低人工复测 | 自动重放中的状态 |
| --- | --- | --- |
| 原生 X11、Wayland、XWayland 分开 | 拖拽、剪贴板、失焦、快捷键、关窗等待保存、恢复副本 | 各自 not_run |
| Fcitx5 | 正文、脚注、表格的预编辑、候选位置、取消及提交 | not_run |
| 中文和英文辅助功能 | 键盘独用、读屏名称、焦点顺序、高对比、长路径、字体回退 | 待实测 |
| Mac 参照 | 相同内容、相同版本与显示模式截图比对 | not_run |

窗口依次测 1360×840、1024×768、880×620、640×480，缩放分 100%、125%、150%、200%。固定一份长稿连续输入 1,000 次，记录 UI 线程及按键到呈现的 p95、峰值内存和慢帧。虚拟显示器截图注明环境。实际桌面与不具备测试条件的平台分别报告。
