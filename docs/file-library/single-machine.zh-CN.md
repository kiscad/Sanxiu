# B04　单机体验：无索引启动、可丢弃索引、资料、联合备份与空间解释

2026-12-25 · B04.01–05、B04.07–13 隔离验证通过；B04.06 与 B04.14 已完成存储层实现与万篇接口压测，桌面实窗接入与像素时延保持待验。

所有开发与测试均在隔离临时目录进行，未改动日用文库、默认保存路径、旧备份任务或远端同步配置。

## 一、无索引快速启动与可丢弃本机索引（B04.01–05）

| 模块 | 路径 | 核心能力 |
|---|---|---|
| 懒加载启动视图 | [fast.rs](../../crates/writer-store/src/file_library/fast.rs) | 仅打开 `FORMAT`、`CURRENT`、`root`、`local`、`directory`、`relations` 共 6 个文件，按需打开单个 `notes-<bucket>` 与单篇 `.note.json`；上次打开稿被删时给出明确 `Fallback` 去向；侧栏按可见切片加载并支持取消预取 |
| 可丢弃本机索引 | [index.rs](../../crates/writer-store/src/file_library/index.rs) | 存于 `cache/index.sqlite`（目录 `0700`、文件 `0600`），仅记录当前稿可搜索文本、标题、预览、统计与链接，不含历史全文、原始对象树、逐笔事务与附件；校验 `library_id`、`instance_id`、`index_version` 与 `parser_version`，错库/错版本/损坏时静默回退且不阻塞保存 |
| 增量追赶与新鲜检索 | [query.rs](../../crates/writer-store/src/file_library/index/query.rs) | `IndexUpdater` 合并同篇任务并在单事务更新条目与分片摘要，拒绝乱序旧修订覆盖新结果；查询固定 `FastView` 与索引快照，排除脏分片/失效条目并叠加最新变动，覆盖全库、组、标签、筛选、快开与反链 |
| 可中断隔离重建 | [rebuild.rs](../../crates/writer-store/src/file_library/index/rebuild.rs) | 在 `cache/.rebuild-<uuid>.sqlite` 优先重建当前组与最近稿，重建中可随时取消或并发写稿；未覆盖完全时 `uncertain_zero = true` 不报确定零命中；追平校验后原子切换至 `cache/index.sqlite` |

集成验证：[file_library_index.rs](../../crates/writer-store/tests/file_library_index.rs)（5 项通过），覆盖 120 篇库仅开 8 文件首稿可读、删稿回退、取消预取、权限与表结构检查、乱序旧任务拒覆盖、旧索引前 50 项全失效后与全量扫描 oracle 一致（含中文单字/双字/任意子串/表格实值/排除占位/脚注），以及重建中断与并发编辑追平。

## 二、导航防陈旧、只读接口与三类导出（B04.06–08）

| 模块 | 路径 | 核心能力 |
|---|---|---|
| 导航与异步防陈旧 | [navigation.rs](../../crates/writer-store/src/file_library/navigation.rs) | `Navigator` 按 `instance_id`、`sequence`、`pane_id`、`scope` 与 `request_id` 校验迟到异步结果，防止快输回车、切组、切库或关分屏跳错稿；链接解析区分 `?created=` 重用 ID、旧式链接与废纸篓，忽略代码块字面量 |
| 单篇只读兼容 | [read_note.rs](../../crates/writer-store/src/file_library/read_note.rs) | 复用 [documents.rs](../../crates/writer-store/src/documents.rs) 同一套 Final Markdown 投影，无索引即可从单次 `FastView` 读取输出 v3 JSON；仅改标签不推进正文修订；过滤批注、行注释、删除文字与占位表元，不跟粘连稿，不建库不修复 |
| 原稿 / 携带包 / 成稿 | [exchange.rs](../../crates/writer-store/src/file_library/exchange.rs) | 明确区分 `locate_original`（附私密提示）、`export_portable_pack`（离线 `verify-pack` 通过，拒绝覆盖与嵌套）与 `export_markdown_final` / 整库 Markdown 预览与发布（附格式损失说明、只读预览、重名消歧、源变更拒发） |

集成验证：[file_library_access.rs](../../crates/writer-store/tests/file_library_access.rs)（3 项通过）。

## 三、剪藏资料、联合备份恢复、轮换与空间解释（B04.09–13）

| 模块 | 路径 | 核心能力 |
|---|---|---|
| 剪藏与课题桥接 | [capture_bridge.rs](../../crates/writer-store/src/file_library/capture_bridge.rs) | 让 [capture.rs](../../crates/writer-store/src/capture.rs) 与 [snapshots.rs](../../crates/writer-store/src/capture/snapshots.rs) 识别 B 文库 `instance_id`；支持课题状态解释、先核对资料版本再幂等写入笔记、切换文库拒绝旧资料句柄、独立资料包重绑并清除继承课题绑定 |
| 联合备份、恢复与轮换 | [backup.rs](../../crates/writer-store/src/file_library/backup.rs) | 备份先取 B03 真实 `Snapshot` 读者锁再拍 `capture-v1` 快照；区分受保护自包含手动备份（`ManualProtected`）、共享资源池日常备份（`DailyShared`：`.sanxiu-b-assets` 与 `.sanxiu-b-capture-blobs`）与仅笔记备份（`NotesOnly`）；支持移开原库离线整库恢复（新 `instance_id`）、单篇差异对比另存收件箱，以及保护全部手动点 + 最新可验证自动点 + 最新含资料自动点的轮换与共享池回收 |
| 空间占用解释 | [space.rs](../../crates/writer-store/src/file_library/space.rs) | 分列活跃现稿、废纸篓、清单、回执、历史、去重附件（含多引用节省量）、剪藏资料、可丢弃索引、受保护/自动备份、共享池、同步缓存与临时区；内建完整性检查（外部篡改即报错），支持单建索引与已验证回收，不按后缀删文件 |

集成验证：[file_library_local.rs](../../crates/writer-store/tests/file_library_local.rs)（4 项通过），覆盖课题全生命周期、旧资料版本引文、独立资料包去授权重绑、移开原库离线恢复续写、仅剪藏变更建点、7 次日常共享备份单份物理去重与逐一恢复、极小预算下三类保护点保全及外部篡改检测。

## 四、S04 万篇文库存储层对照（B04.14 存储部分）

2026-12-25 · Ubuntu x86_64、ext4、Rust 1.100.1、`--release` 构建 · 原始数据：`artifacts/file-library-b04/s04-b04.json`。

复跑命令：

```bash
cargo run --locked --offline --release -p writer-store --example file_library_b04_scale
```

| 指标（S04：10,000 篇 × 1 KiB） | B01 受控 SQLite | 方案 B（B04 存储接口） | 说明 |
|---|---:|---:|---|
| 首次可写打开（无索引） | — | **1.88 ms**（仅开 **8** 个文件） | 6 清单 + 1 桶 + 1 原稿，不扫描全库 |
| 首次可写打开（健康索引） | 278.78 ms | **5.49 ms**（仅开 **8** 个文件） | 比 B01 SQLite 快约 **50.8 倍** |
| 侧栏首屏 50 / 5,000 篇（健康索引） | — | **1.45 ms**（0 篇原稿打开） | 瘦表 `index_notes` + SQLite `LIMIT/OFFSET` 下推 |
| 万篇索引全量重建 | — | **3.12 s**（索引 16.60 MB） | 可随时删除或中断重来 |
| 1,000 笔编辑 + 索引增量追赶 | — | 追赶 **124 ms**；总进程写入 **9.87 MB** | 100% 校验 `s-00000` 第 1,000 版摘要 |
| 100 次快开查询（50 行页，含单字/双字中文） | P50 90.0 / P95 **102.8** / P99 118.2 ms | P50 **88.2** / P95 **96.7** / P99 **100.4** ms | 拆表 + 两阶段标题优先 + 顺序 `+sheet_id` 扫描，**已优于 B01 SQLite**；距 ≤ 60 ms 进阶目标仍需倒排/trigram 预筛 |
| 真实桌面按键到像素 / 实窗启动 | 未测 | **未测（`real_window: false`）** | 当前无头环境缺少 `fontconfig` 桌面构建依赖，留待实窗环境完成 B04.06 与 B04.14 终验 |

### 复跑全部存储回归

```bash
cargo test --locked --offline -p writer-store --test file_library_index --test file_library_access --test file_library_local
cargo test --locked --offline -p writer-store
cargo clippy --locked --offline -p writer-store --all-targets -- -D warnings
python3 -B tests/file_library/test_reader.py -v
```
