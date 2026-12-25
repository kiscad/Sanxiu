# B01　开发前对照与存储入口

2026-12-24 · B01.01、B01.02、B01.10 和 B01.03 的 S02–S04 样本 · 仅合成文库

**现行 SQLite 已经限制新写入的全文检查点。** [保存路径](../../crates/writer-store/src/writer_queue.rs)的 `save_revision` 每次只给该稿保留最近两份自动检查点。事务和命名版本另存。旧稿如果一直没有新编辑，已有检查点仍可能留在库内。以现行实现作受控对照，额外用一次保留全部检查点的复现试验观察历史累积。以下结果不代表 B 的性能。

## 固定输入和隔离范围

- 工作区起点为 `065de4e24277f6cb59b628505092f72e66fa023b` 加当时的本地改动。包括未提交的剪藏模块、联合备份、原名附件、同步协议与设备恢复等。仅检出该提交不能重现此次对照。
- 本机 `artifacts/file-library-b01/` 下的 `before.tar.gz` 保存 1,087 项构建输入。包含工作区 Cargo 清单、锁文件、应用源码与资源、crates、xtask、内置 vendor 以及剪藏扩展的源码与构建配置。排除 Git 元数据、构建产物、日用文库、账号设置和独立的 dotlottie-lab。第三方 Rust 依赖按 Cargo.lock 使用本机缓存。该目录由 Git 忽略，换机需另带快照。逐项哈希在 `before.sha256`，当时的改动路径在 `dirty.txt`。
- 快照 SHA-256 为 `8de2f4c816f364242e83f721e1a8282d5f4088bf733d9754025a31d5c818df5c`，Cargo.lock 为 `f7ba1a8bd571dbb33b34791da3aaa71328d45a532cc2b60180475573e2db2c49`。已在空目录展开、逐件验证，未加测试工具前完成离线 release 构建。随后只加入下列两个测试文件。
- Ubuntu x86_64、Intel Core i5-12400、ext4、Rust 1.100.1、Cargo 1.100.1。writer-store 使用默认特性、rusqlite 0.39、内置 SQLite、WAL 和 FULL。无桌面、无云端。每组独立进程，以空环境仅指定隔离 TMPDIR，测试只在自动生成的新私有临时目录操作。没有打开已存在文库的参数，无默认路径回退，不运行桌面、投递宿主、备份轮换或同步。
- [开发与日用环境](../acceptance/profiles.zh-CN.md)继续沿用现有分离规则。B 的试验工具必须显式指定输入副本和全新输出。不得调用日用启动指针、托管剪藏队列或已有仓库的授权入口。正式安装与多端误选测试留在 B03.01、B05.13。

## 复跑

[样本与操作](../../tests/file_library/baseline_samples.rs)仅使用编辑模型，定义确定的原文、按字节定位的对象、有序操作与预期。每次重开从初始参数和修订号直接算出期望内容。旧格式的建库、调用、检查点计数和故障注入仅在 [SQLite 测量入口](../../crates/writer-store/examples/file_library_baseline.rs)中。新实现可以直接复用样本，也可以取 `--trace` 的 JSON Lines，按顺序读取建组、建稿、事务、重开与丢回执等事件、期望终稿和快开结果。重放时应从已核对的前一状态取得编辑前摘要，历史事务没有重新提交权限。

在项目根运行。第一段用开发前快照，第二段启动测试。省略第一段并将 `cd` 所在行换为项目根，可以测当前工作树。请确保临时目录与对照盘位于同一种文件系统。

```bash
set -euo pipefail
umask 077
out="$PWD/artifacts/file-library-b01"
run=$(mktemp -d "$out/run-XXXXXXXX")
tar -xzf "$out/before.tar.gz" -C "$run"
(cd "$run" && sha256sum -c --quiet "$out/before.sha256")
mkdir -p "$run/crates/writer-store/examples" "$run/tests/file_library"
cp crates/writer-store/examples/file_library_baseline.rs "$run/crates/writer-store/examples/"
cp tests/file_library/baseline_samples.rs "$run/tests/file_library/"
cd "$run"
```

```bash
cargo build --locked --offline --release -j 3 -p writer-store --example file_library_baseline
exe=target/release/examples/file_library_baseline
results=$(mktemp -d "$PWD/target/b01-XXXXXXXX")
for name in s02 s03 s04 s02-all s03-long; do
  env -i TMPDIR="$results" "$exe" "$name" --trace | sha256sum
  env -i TMPDIR="$results" "$exe" "$name" > "$results/$name.json"
done
```

## 实测记录

每组只运行一次。提交数只含编辑，初建文库和笔记另计。时间单位为微秒，统计从提交调用到返回相应修订回执。空间取关闭写者后根目录普通文件的字节数，另记录每千次编辑及长读结束前的主库、WAL、共享内存合计。样本无附件。原始汇总和采样点在本机 `artifacts/file-library-b01/<组名>.json`。文件字节、分配量、进程写入量三者的含义不同。

| 组名 | 稿件数 | 已确认编辑 | 检查点 | 关闭后字节 | 分配字节 | 回执 P50 / P95 / P99 |
|---|---:|---:|---:|---:|---:|---|
| s02 | 1 | 5,910 | 2 | 3,751,936 | 3,756,032 | 1,658 / 2,776 / 4,524 |
| s02-all | 1 | 5,910 | 5,911 | 197,521,408 | 197,525,504 | 仅复现空间增长 |
| s03 | 1 | 10,000 | 2 | 5,271,552 | 5,275,648 | 1,079 / 5,151 / 15,011 |
| s03-long | 1 | 100,000 | 2 | 54,935,552 | 54,939,648 | 4,625 / 5,380 / 13,705 |
| s04 | 10,000 | 1,000 | 10,001 | 43,143,168 | 43,147,264 | 4,897 / 19,477 / 24,580 |

**S02**　正文固定 16,352 B，13 张表格合计对象 JSON 14,282 B。每次替换 6 个数字，每 137 次修改首表，一个事务可以同时包含正文和对象修改。共 44 种对象状态。两组操作流 SHA-256 均为 `e8a829e852603b228dece69bfe5224527e56628dbfecf79f62714e10b8216871`。最终正文、对象和成稿摘要完全相同。检查 13 个单元格真值、最后一处修改和占位文字排除。`s02-all` 仅在新临时库通过触发器忽略检查点删除，刻意保留 5,911 份全文。重复扫描带来额外开销，耗时不能代表旧版。固定长度稿也不能用来反推真实文库大小。

**S03**　固定 1 KiB 的稿件，每次只改开头 6 个数字。每 1 万次中在第 100 笔前固定只读快照，第 612 笔前释放，第 4,097 笔模拟已提交但回执丢失并以同一请求重试，第 9,000 笔前重开。丢回执的样本只将成功重试计入回执耗时。1 万次产生 10,001 次提交尝试和 10,000 条已存事务。10 万次回放产生 100,010 次提交尝试，重开终稿为第 100,000 版，保留 100,000 条事务。固定长度且检查点数量有上限时，日志及其索引仍会增加。1 万次试验中长读结束前占用 22,208,984 B，释放后 WAL 仍能继续被复用。B 的停止与重启回收另由 B03.15 验证。

**S04**　每篇初始 1 KiB，5,000 对跨组重名稿。第一篇追加 1,000 个字符，100 次查询分别匹配中文单字、双字、英文和同名标题，逐次核对前 50 或全部 2 个结果的 ID 及顺序。存储接口重开至首篇加载用时 278,775 微秒。快开接口 P50 / P95 / P99 为 89,981 / 102,779 / 118,212 微秒。该轮测量未经过桌面缓存，未清系统页缓存，同机有其他任务。后续比较需同条件重测。

**读数边界**　所有组都走真实写队列和逐笔提交，每笔成功编辑为一个批次，核对 changes 总数、重开终稿、成稿、SQLite 完整性及外键。Linux 进程计数 `write_bytes` 从首次编辑前到写者关闭，包含日志、重试及中途重开。峰值 RSS 覆盖整个进程。设备物理写入、按键到像素、首篇实窗可写和冷启动均为未测。保留[原实窗探针](../../tests/desktop/scale.py)及其[适用范围](../../tests/desktop/scale.md)，后续 B04.14 需换用同一批样本，另测真实窗口。

## 存储入口和接入顺序

表内路径分别相对于 `crates/writer-store/src` 和 `apps/writer/src`。这里只规定 B 的接入方式。旧路径继续服务旧库。开发前静态定位结果在本机 `artifacts/file-library-b01/entrypoints.txt`，包含测试与注释。业务边界需结合表内调用链核对，不能仅按关键字命中数量判断是否已接入。

| 类别与现有入口 | 当前依赖和需要调整的行为 | B 处理和验收 |
|---|---|---|
| 识别与启动 · profile、preferences、startup、vault、cli | 安装环境、WRITER_DATA_DIR、vault.json、旧指针歧义、库预览、切库、命令分派，部分位置直接检查 library.sqlite | 显式区分格式与实例，拒绝混合目录，旧入口不得创建空库。B02.02、B03.01、B05.13 |
| 创建与升级 · vault_lock、writer_queue 的 open_inner、schema | 目录锁后直接开 SQLite，可能建表、备份、修复引用和索引、切 WAL | 迁出只读快照，需升级时仅处理副本。B 写者另走互斥与发布。B02.02、B03.01–04 |
| 只读 · library、note_links、navigation、find、recent | 普通 open_conn 可取得租约、创建连接并配置 WAL。列表、关联、搜索、快开与多篇导出均查旧表 | 固定已提交根，原稿按需读，索引仅可加速。B03.03、B04.01–06 |
| 只读与分享 · documents、cli 的 read-note、delivery、markdown/export | 独立只读连接核对检查点和阅读副本，成稿过滤与普通编辑的读取权限不同 | 使用同一代正文与标签，成稿投影失败即停止。B02.09、B04.07–08 |
| 修改 · saving、writer_queue、editor_session | 编辑队列加回执，结构操作通过 write 闭包取得连接，工作区也能异步入队 | 统一请求和回执，独立持久化工作区，重试须核对内容。B03.02、04–13 |
| 修改 · library、m04_ops、commands | 目录、课题、批量移动、排序、标签、目标、收藏、筛选、置顶、废纸篓和工作区存在绕过编辑队列的直接事务 | 清单保留真实次序，结构变更进统一队列。B02.04、B03.09–11 |
| 导入与恢复 · markdown、markdown/import、recovery、restore-drafts | 按主库路径检查来源，整批导入用 write 闭包，恢复另开新库 | 固定预览后重验，导入一次发布，草稿单独保留。B02.06、B03.10、12、B04.08 |
| 附件 · assets、assets/pending、named、references、attachments | 导入和整理用写闭包，登记、引用修复、临时文件与预览读取可直接操作连接或目录 | 核对原名、哈希、授权和未绑定地址。随提交发布，预览不可赋权。B02.05、B03.08 |
| 修复与清理 · assets/catalog、dotlottie_cleanup、backup/recovery、gc_orphan_assets | 独立开连接盘点、修复、移除附件和旧动图缓存，UI 和 CLI 均可触发 | B02 只读报告，后续按保护引用预览并重新确认。B03.14、B04.13 |
| 剪藏 · capture、query、ingest、snapshots、capture/bridge、command、details | 独立资料 SQLite 与主库身份和课题查询耦合，浏览器投递另有本机授权和队列 | 仅在副本保留资料，另绑本机实例，拒绝继承投递与同步权限。B02.06、B04.09–11 |
| 备份 · backup、objects、captures、notes、history | SQLite 在线备份、只读预览、两种共享池，单篇恢复通过写闭包 | 旧档案从隔离副本恢复，新备份固定根和资料版本。B02.08、B04.10–11 |
| 轮换 · backup/retention、history/cleanup、space | 校验库文件名、日志、目录和锁，按卷估算和回收 | 工作库、备份池、缓存独立核算，受保护快照与未知文件不可删。B02.07、B03.14、B04.12–13 |
| 传输 · drive、repository、merge、sync/protocol、origin、transfer、branches、leave | 旧包行流、分块、合并临时 SQLite、自动接收写闭包，绑定依赖主库文件身份 | 旧格式限只读导入，B 用独立仓库、独立身份与明确分支。B02.08、B05.01–08、11 |
| 仓库与文库嵌套 · sync/host、protocol/host、offline、rebuild、sealed、vps、preflight、systemd 定时整理 | 创建、申请密钥、浏览归档、恢复、重建和裁剪多处仅检查 library.sqlite，包含远端脚本与祖先目录 | 对所有格式和嵌套位置拒写。旧保护格式不能自动降级。B03.01、B05.03、08–10 |
| 测试与验收 · writer-store/tests、tests/desktop、tests/sync、xtask、扩展 journey | scale、pins、x11、workflow、剪藏与同步夹具直接插表或检查文件，应用内测试也有直连 | 原测试留作旧库回归。B 共用操作轨迹和独立预期，分别实现适配器。B01.03、10、B02.10、B04.14、B05.14 |
