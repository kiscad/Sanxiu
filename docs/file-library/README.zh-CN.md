# 文件文库试验 · B01–B04（存储与单机引擎）

**目前已完成隔离旧库迁出与独立核对（B01–B02）、安全保存与回收（B03），以及无索引快速启动、可丢弃本机索引、单篇只读兼容、原稿/携带包/成稿导出、剪藏桥接、联合备份恢复与空间解释（B04.01–05、07–13）。** 桌面主界面接入、实窗像素时延对照（B04.06、B04.14）与多机远端同步（B05）尚未完成；日用文库、默认保存、旧备份轮换和远端同步仍按旧格式运行。请保留旧库、原备份和旧仓库。

## 先试一篇

本机的 `artifacts/file-library-b02/` 存放完全合成的 `demo`、库外 `demo-report.json` 和 `demo-pack`。其中 `s-00000` 含 13 张表格、一个名为“初稿”的版本、一个标签，以及同时用于正文插图和独立附件的图片。旧端样本已移除。只需 Python 3.9 或以上版本及标准库。在项目根执行下列命令。

```bash
out=artifacts/file-library-b02
reader=tools/read_file_library.py
python3 -I -S "$reader" verify "$out/demo"
python3 -I -S "$reader" compare "$out/demo" "$out/demo-report.json"
python3 -I -S "$reader" read "$out/demo" s-00000
python3 -I -S "$reader" verify-pack "$out/demo-pack"
```

只看原文会看到 `(tbl)`。完整表格单元格在 `demo-pack/note.json` 的 objects 里，正文在同一文件的 source。示例未经加密，全部是合成数据。本机另有 `artifacts/file-library-b02/sanxiu-offline-demo.tar.gz`，解包后从随包说明开始，不依赖源码树。以上目录由 Git 忽略，另一个工作区可以按[演示步骤](demo.zh-CN.md)重新生成。更多命令见[独立读取、单篇包与抢救](reader.zh-CN.md)。

## 迁出一个停写的隔离副本

[迁出命令](../../crates/writer-store/src/bin/file-library.rs)需要 Rust 工具链与可用的 python3。迁出器嵌入同一份 [Python 读取器](../../tools/read_file_library.py)，使用隔离模式独立复读，不从文库加载代码。首次构建需已有 Cargo 依赖缓存或允许 Cargo 获取项目依赖。以下为 Bash 示例，路径均需替换为隔离试验位置。

```bash
set -euo pipefail
umask 077
cargo build --locked --offline -p writer-store --bin file-library
tool=target/debug/file-library
old=/path/to/stopped-vault-copy
work=/path/to/private-output
new="$work/new-library"
"$tool" preview vault "$old" "$new" > "$work/preview.json"
```

检查预览中的来源、内容计数、归档、`pending` 与 `external_review`。预览也会复制并检查所有数据，需要足够临时空间。完成后不会留下指定目标。源库与输出父目录须分离，父目录应由本账号控制，目标名必须未使用。不要让文件夹同步软件同时改写。停止旧端后应一起保留数据库、WAL、原始附件树、剪藏目录及其他旧档。漏带 WAL 时单靠主库无法证明最后编辑已包含。

```bash
"$tool" export vault "$old" "$new" > "$work/export.json"
python3 -I -S tools/read_file_library.py compare "$new" "$work/preview.json"
python3 -I -S tools/read_file_library.py list "$new" > "$work/list.json"
```

预览与导出各自取得快照，属于两次独立操作。两次之间旧库可能变化。外部 compare 对比用户逻辑内容，预览与导出的新实例身份可不同。工作区、剪藏资料与日志归档另核对。请将完整导出报告另行保存。包含真实用户内容时，报告、终端输出、暂存文件和包均需私下保管。

| 需要读取的来源 | 命令中的输入及参数 |
|---|---|
| 旧工作库目录 | `vault SOURCE NEW_DIR`。仅在私有副本处理 WAL 和兼容升级，详见[快照](snapshot.zh-CN.md) |
| 旧手动或自动备份 | `backup BACKUP_ROOT NEW_DIR --version bk-…`，或 `backup BACKUP_DIR NEW_DIR`。共享布局必须保留相邻的附件池与剪藏池 |
| 自包含的旧 v1 包 | `repository FILE NEW_DIR` |
| 完整离线仓或封存目录 | `repository REPOSITORY NEW_DIR --version ID`，指定 32 位小写十六进制版本。也支持协议原名的可恢复包或清单及所需块。详见[档案覆盖和拒绝条件](legacy.zh-CN.md) |
| 同时核对投递与草稿 | 在命令末尾追加 `--browser-spool DIR` 或重复追加 `--recovery DIR`。仅接收明确提供的独立目录，详见[本机资料](resources.zh-CN.md) |

- **预览与发布**　标准输出是 JSON，标准错误给出失败原因，失败退出码非零。`published` 表示本次是否发布，`differences` 对应独立读取器从文件重新计算的差异。每次成功核验必须为 0。库内 `local/migration.json` 在发布前写入，不含事后发布标志。真正的入口是 CURRENT。
- **需要留存的材料**　`counts` 是旧表行数，`inventory` 包含分项摘要，`archive.per_sheet` 按匿名篇号登记未转为活动稿的旧检查点、逐笔事务和旧未绑定地址。恢复这些历史仍需要原旧库或档案。命名版本在新库 history 中，所有登记附件均按完整摘要校验。剪藏资料仍有独立的本机 SQLite，笔记无需 SQLite。详见[格式和 21 张旧表去向](format.zh-CN.md)。
- **本机事项**　`pending` 涵盖发现的恢复副本、未决引文、分离资料及外部恢复包清单。若缺少浏览器队列目录，`external_review` 会标记未核对。磁盘工具无法证明编辑器内存中没有草稿，因此始终保留该提示。外部恢复包仅核验与登记，不会重新应用到当前稿中。单独的剪藏包不能替代含课题关系的联合备份。
- **受阻时**　缺件、关系错误、校验失败、非空投递队列、版本未知、加密或只有祖先记录的仓库都不能按完整来源导出。不会猜选最新版本或用空内容补缺。未指定的独立资料、原名冲突或未登记文件应回来源核对。仅部分原稿可用时，用独立读取器的 inspect 和 extract 抢救。
- **空间和中断**　写入只发生在目标父目录同卷的私有暂存区。按恢复输入、主库与 WAL、附件、剪藏及原稿分步检查剩余量，各步预留 4 MiB。原稿估算含每稿 4 KiB 开销，未覆盖所有文件系统分配和转义膨胀，不是空间预留。失败后先核对是否已有完整目标。若目标存在，先 verify 和 compare，禁止覆盖。若不存在，确认来源仍一致再重试。进程被杀可能留下私有的 `.sanxiu-b02-*`，不要将其当成已发布库或交给旧程序打开。

## 本轮验收

2026 年 12 月 24 日 · Ubuntu 24.04 x86_64、ext4、Rust 1.100.1、Python 3.12.3，默认特性。起点为 065de4e 加未提交工作树，本机留有[基线说明](baseline.zh-CN.md)所列构建输入。全部只使用隔离合成材料。旧端实窗和设备物理写入未测。以下记录按[任务清单](../FILE_LIBRARY_TASKS.zh-CN.md)归档。

| 材料 | 核验与结果 |
|---|---|
| S01、S05、S07 | [规模记录](samples.zh-CN.md)覆盖 15 篇有效稿、3 篇废纸篓、同名同序、置顶、空组、长稿到 2 MiB 及七份共享备份。恢复后 700 篇次正文、修订和 64 MiB 附件通过 |
| S02 | [基准](baseline.zh-CN.md)按真实写队列各回放 5,910 次编辑。另用[大历史迁出测试](../../crates/writer-store/tests/file_library.rs)在一次事务内合成相同规模的完整历史，得到 5,911 份全文和 5,910 条事务。最后一稿逐字、逐对象一致。新库一份原稿 31,481 B，全部常规文件 37,051 B，旧档单独保留。详见[样本口径](samples.zh-CN.md) |
| S03、S04 | [与文件格式无关的输入轨迹](../../tests/file_library/baseline_samples.rs)包含长读、回执丢失重试、重开、固定大小改写、万篇跨组重名和 100 次快开。已保留[旧端受控结果](baseline.zh-CN.md)，尚无 B 日常编辑与搜索时延数据 |
| S06 | [旧成稿回归](../../crates/writer-store/tests/documents.rs)确认私密注解、已删内容和占位单元格被过滤。独立原稿保留私密对象，单篇包排除相邻稿、剪藏和历史特有资源。[资料用例](../../crates/writer-store/tests/file_library_resources.rs)核对旧版本引文、事件、课题、划线、图片和阅读进度 |
| S08 | [快照测试](snapshot.zh-CN.md)、[旧备份和仓库](legacy.zh-CN.md)、[中断测试](../../crates/writer-store/src/file_library/tests.rs)及[独立读取器测试](../../tests/file_library/test_reader.py)覆盖 WAL、日志损坏、重名冲突、链接、无权限、缺件、同长度损坏、非法锚点和未知能力。见下文故障边界 |
| S09 | 使用[多机原有样本](../../tests/sync/machine_trial.bundle)生成三个独立旧实例。A 与 B 同修订异文，C 离线删除。三份迁出逻辑摘要互异。移除三套输入与成品，从选定的 B 端旧包恢复到空目录 D。正文、文件引用、命名版本、收藏、标签与附件均符合预期，四个本机身份不同。多机分歧与回退的后续轨迹沿用[现有试验](../acceptance/machines.zh-CN.md)，本轮未启动真实远端 |

### 发布故障与无索引恢复

[测试子进程](../../crates/writer-store/src/file_library/tests.rs)分别在复制资源后、独立核验后、目标改名后、目录同步后模拟存储空间耗尽及进程直接退出。前两处没有公开目标，后两处可见的目标均能通过逐项复核。重试不会覆盖，源主库字节不变。另测同字节替换源文件、替换归档、篡改暂存结果、抢占目标名、替换父目录和投递队列晚到，均拒绝发布。此测试不能代替物理断电或其他文件系统的耐久性验证。

[端到端测试](../../crates/writer-store/tests/file_library.rs)在 Linux seccomp 禁止创建及连接套接字后重跑，先验证 socket 返回 EPERM。测试移除临时旧库，沿入口找回三篇稿件，含一篇废纸篓、两个命名版本、一张图片、13 张表格、脚注套批注、标签、链接和课题。另对照移组、置顶、粘连、目标、筛选和工作区。移除 B 库后，散落原稿能原样提取并提示缺少的图片。携带包可独立复核原稿和图片。等长篡改图片后核验失败。另存草稿及其资源损坏时，中止迁出，已保存正文不受影响。

本机 `artifacts/file-library-b02/` 下的 `store-tests.log`、`scale-tests.log`、`reader-tests.log`、`offline-final.log` 与 `clippy.log` 保存复跑结果。Rust 常规测试 231 项通过、6 项默认跳过，另跑其中 2 项文件文库大样本均通过。独立 Python 测试 7 项通过，网络受限重跑 7 项 Rust 端到端测试通过。Clippy 严格检查、改动文件的 rustfmt 与 Ruff 通过。

## B03 安全保存验收

2026 年 12 月 24–25 日 · Ubuntu x86_64、ext4、Rust 1.100.1、Python 3.12.3，默认特性。在隔离临时目录完成 B03.01–15 开发与验证，未接入桌面默认文库、旧备份任务或远端同步。

| 专题 | 核心验证内容与结果 | 详细文档 |
|---|---|---|
| 创建、互斥、提交与回收（B03.01–04、06、14） | 旧端拒写保护（含残缺标记）、跨进程物理互斥与别名拒绝、无索引跨进程读者固定、64 组提交故障边界（11 阶段 × crash/ENOSPC/IO × create/merge）、介质错误冻结与上一代只读预览恢复、可预览可中断 `.retired/` 回收及未知文件停删 | [durability.zh-CN.md](durability.zh-CN.md) |
| 本机回执与失联会话（B03.05、13） | 会话/序列/请求摘要幂等校验、合批逐笔回执、乱序确认、4,096 条环形窗口边界（第 100 / 4,095 / 4,096 / 4,097 条）、跨会话迟到拒接、维护提交不挤掉上一内容恢复点 | [receipts.zh-CN.md](receipts.zh-CN.md) |
| 目录关系与跨篇提交（B03.09–10） | 课题/组/排序/置顶上限/移组/粘连/废纸篓放回、元数据改动不重写原稿字节、批量导入/拆分/合并/复制/历史副本原子提交与嵌套图片权限核对 | [operations.zh-CN.md](operations.zh-CN.md) |
| 编辑器、等待与草稿抢救（B03.07–08、11–12） | 后台合批（150 ms 停笔 / 500 ms 连续上限）、附件与撤销语义、慢盘非阻塞输入、取消退出与组字保护、子编辑独立处置及 `PACK.json` 跨卷草稿抢救与新库续写 | [editor.zh-CN.md](editor.zh-CN.md) |
| 空间上限与长稿写入（B03.15） | S03 1 万/10 万次改写关闭后均收敛至 82 文件 / 1.10 MiB 分配（受控 SQLite 52.39 MiB）；真实 `Editor` 线程停笔确认 P95 = 173.0 ms（≤ 350 ms）、持续输入最老年龄 P95 = 475.1 ms（≤ 750 ms）；S05 64 KiB–2 MiB 长稿进程写入量仅为受控 SQLite 的 1/48 至 1/128 | [write-baseline.zh-CN.md](write-baseline.zh-CN.md) |

### 复跑验证

`writer-store` 全量常规测试 269 项通过、0 失败（含 34 项 `file_library` 单元测试及 36 项 `file_library*` 集成测试）；独立 Python 读取测试 7 项通过；`cargo clippy --all-targets -- -D warnings` 零警告通过。

```bash
cargo test --locked --offline -p writer-store
cargo test --locked --offline --release -p writer-store --test file_library --test file_library_scale -- --ignored --nocapture
cargo clippy --locked --offline -p writer-store --all-targets -- -D warnings
python3 -B tests/file_library/test_reader.py -v
```

## B04 单机体验（存储与索引引擎）

2026 年 12 月 25 日 · B04.01–05、B04.07–13 已在隔离环境通过集成验证；B04.06（导航引擎已完成，待接桌面窗口）与 B04.14（万篇接口压测已完成，待实窗与快开 trigram/FTS 优化）保持待验。详见 [single-machine.zh-CN.md](single-machine.zh-CN.md)。

- **无索引首稿可写与可丢弃索引**：10,000 篇 S04 样本无索引首开仅读 **8 个文件、耗时 1.88 ms**（健康索引 5.49 ms，B01 SQLite 278.78 ms）；`cache/index.sqlite`（权限 `0600`）采用瘦表 `index_notes` + 独立 `index_bodies`，支持增量追赶、脏分片新鲜检索、可中断优先重建与一键重建。
- **只读与三类交换**：无索引 `read-note` v3 JSON / Final Markdown 投影与旧端一致；明确区分查看原稿、离线可验携带包与成稿 Markdown 预览/发布。
- **剪藏、联合备份与空间解释**：`capture-v1` 绑定 B 实例身份；支持受保护自包含手动备份、共享池日常去重备份、移开原库离线恢复续写、三类保护点轮换与逐项空间明细。

## B05 多机同步引擎与切换评审

2026 年 12 月 25 日 · B05.01–B05.08（独立远端版本、内容寻址本地仓、本机绑定、安全发布、保护接收、三方合并、冲突副本、基线与墓碑保护）及 B05.15–B05.17（迁入预检、三种回退演练与切换评审材料）已完成隔离验证；真实 SSH / 加密仓、自动交接、物理断电与多平台桌面实机取证（B05.09–B05.14）保持待验（Google Drive 同步已移除）。详见 [sync-and-switch.zh-CN.md](sync-and-switch.zh-CN.md)。

**当前边界与切换结论**　方案 B 的全套存储、安全保存、索引、备份、空间与本地多机同步引擎均已在隔离测试环境通过回归；但因万篇快开 P95（96.7 ms，已优于旧版 102.8 ms，距 ≤ 60 ms 进阶目标尚有差距）、实窗接入、真实 SSH 网络与物理断电取证尚未完成，**现阶段继续维持旧版 SQLite 作为日用默认文库，不切换日用路径**。
