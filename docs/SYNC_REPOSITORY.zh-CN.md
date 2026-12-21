# 散修同步仓库格式与验证

迁移到另一台主机时，停止写入后复制**整个目录**，保留所有文件名，在副本上运行 `writer verify-repository 目录 同步名称`。单独保存某一天的稿件时，使用 `writer export-bundle` 将选定版本导出为自包含文件。具体步骤见[接入、备份与恢复](VAULT_SYNC.zh-CN.md#离线恢复和迁移)。

## 如何读普通仓库目录

每个同步目标使用一个扁平目录。多个同步名可以共享目录。各名称有独立历史，内容块只在同一名称内复用。没有额外的指针文件或服务端数据库。

| 文件 | 标准名称 |
| --- | --- |
| v1 独立包 | `01-{ns}-{parents}-{digest}-{sha}-{time}-{count}.bundle` |
| v2 清单 | `01-{ns}-02-{parents}-{digest}-{sha}-{time}-{count}.bundle` |
| 内容块 | `02-{ns}-{sha256}.object` |
| 可选设备标识 | `03-{ns}-{版本 ID}-{12 位标识}.origin` |

[手动发送的偏好](acceptance/preferences.zh-CN.md)也使用内容块格式，使用独立的前缀和时间分桶，不属于笔记版本图。归档、迁移和备份要保留这些文件。不能仅按笔记清单引用来删除块。

设备标识文件的内容是它的文件名，不含路径。标识由本地文库绑定信息和同步名称派生，不上传主机名、用户名或绝对路径。它可以随文库迁移或重建而变化。旧版可以忽略该文件。缺失或多个来源相互矛盾时显示来源未知。它只帮助识别设备，不参与版本 ID、父子关系或批准比较。归档会保留并核验这些文件。

- `ns` 取同步名称 UTF-8 字节的 SHA-256 前 16 位十六进制字符。界面会去掉两端空白，区分大小写。离线命令需提供保存后的精确名称。
- 版本 ID 取完整文件名（含 `.bundle`，不含路径）的 SHA-256 前 32 位十六进制字符。`parents` 为初始版本的 `0`、一个父版本 ID，或顺序拼接的两个父版本 ID。
- `digest` 为规范行流的 SHA-256，涵盖附件标识、历史和废纸篓。它与打包时间、SQLite 页布局和界面状态无关。`sha` 校验实际文件的全部字节，v2 按原始 JSON 字节计算。重新排版也会改变校验值。
- `time` 为 Unix 秒，`count` 为笔记数，包含废纸篓。文件名中的数字和哈希均为小写十六进制。

没有后继的版本在列表中标为 `HEAD`。多条 `HEAD` 意味着并发分支，不能靠修改时间排序选出胜者。缺少父版本、版本记录重复或分支头超过 32 个时，同步会停止。初次绑定需要手动确认。新客户端可继续使用 v1 历史。v2 使用相同版本前缀并增加字段，旧客户端遇到未知格式时会停止，避免误判仓库为空。

## 一个版本包含什么

### v1 独立包

头部共 37 字节，依次为 13 字节的 `SANXIU-VAULT\x01`（末字节为数值 1）、创建时间 `i64`、压缩行流大小 `u64`、展开大小 `u64`，整数使用小端序。随后是 zlib 压缩行流、按哈希排序的每个引用附件（`u64` 长度及原始字节），最后是前述所有内容的 32 字节 SHA-256。

行流遵循[固定表、列和主键顺序](../crates/writer-store/src/drive.rs)。每行以 `u32` 长度开头，每表以零长度结束。字段标签 0 表示空值，1 后接 `i64`，2 后接 `u32` 长度及文本字节。恢复时使用客户端定义的数据库结构和参数化语句。接收的数据不能指定 SQL 或附件路径。

### v2 清单与内容块

无附件且展开行流不超过 64 KiB 时，继续写入 v1。其余版本使用 [v2 分块和重建代码](../crates/writer-store/src/drive/repository.rs)。清单有以下字段。

| 字段 | 含义 |
| --- | --- |
| `format`, `namespace`, `parents`, `created`, `digest` | 格式号 2、命名空间、父 ID 数组、十进制 Unix 秒、完整行流摘要。初始版本用空数组 |
| `rows[]` | 按顺序记录每块的 `sha256`、压缩长度 `bytes`、原始长度 `expanded` |
| `assets[]` | 记录每件附件的整体 `sha256`、总长度 `bytes`、顺序排列的块摘要数组 `blocks` |

正文、历史与元数据共同组成行流。按内容选择边界，通常每块 64–512 KiB，末块可以更小。各块独立 zlib 压缩，以**压缩后**的字节计算块摘要。附件按 4 MiB 定长切块，末块可更小，直接对原始字节计算摘要。这样改动一篇笔记时，未变化的附件可以复用。

每份清单都完整列出了该版本需要的块。**恢复某一版**只需那份清单和同目录内它引用的全部块。**继续同步**需要完整历史。请勿把一份 v2 清单当成独立备份，也不要按文件时间清理块。

## 发布、接收与故障恢复

1. 客户端读取目录和版本关系，在本机生成一致快照。上传缺少的块，再复核本机摘要、分支头和块列表。SSH 在一次会话中批量校验复用块的长度和 SHA-256。Drive 优先比较返回的摘要，缺少 SHA-256 时会限量读回对应块校验，可能产生显著下载流量。
2. 最后发布版本文件，再次读取分支头。并发上传可能形成两个版本，双方都保留。若中途断线，已完成的块可以在下次复用，未完成的块需要重新传输。当前没有块内断点续传和远端自动垃圾回收。
3. 接收时可复用本机已校验的附件片段和缓存。按清单重建独立包，经 v1 解码器核对内容后才可应用。接收前为当前文库创建受保护备份。界面的「完整性校验」会绕过缓存检查远端所有最新分支。`verify-repository` 在本地副本逐版校验全部历史，耗时随历史总量增长。
4. 合并发布后，如客户端没收到成功响应，本机待确认记录仅在目标、共同版本、本机摘要和远端实际历史都吻合时有效。无法确认时重新比对。实现见[传输](../apps/writer/src/sync/protocol/transfer.rs)、[待确认记录](../apps/writer/src/sync/protocol/recovery.rs)和[离线恢复](../apps/writer/src/sync/protocol/offline.rs)。

当两个分支有唯一可用的共同版本，且本机状态允许时，可以做[笔记级三方合并](../crates/writer-store/src/drive/merge.rs)。例如 A 和 B 分别发布不同笔记，仍停留在共同版本的 C 也能合并它们。同篇双改可保留两份。多个分支需两两具有相同的唯一共同祖先，且本机持有准确的已发布分支或从该祖先起步。散修按分支 ID 顺序用同一基准试算所有变化，确认能完整组合后才发布。分叉点不同、变化冲突或结构不兼容时暂停，用户可预览和独立导出每个最新分支。多个分支会逐对记录父版本关系，已发布历史继续保留。

## 容量和信任边界

| 项目 | 当前限制 |
| --- | --- |
| 单个独立包、展开行流 | 分别不超过 64 GiB |
| 单行 | 64 MiB |
| 单份 v2 清单 | 16 MiB，另有分块数量校验 |
| SSH 或 Drive 单次目录列表 | 16 MiB，包含相同目录下其他同步名带来的开销 |
| 文库内 `.sync-cache/` | 传输后按 512 MiB 预算尽力清理，仅管理带散修标记的目录 |

实际可用容量取决于最先达到的限制。目录过大时，应完整归档、验证和试恢复，再在**新目录**建立同步。仅更换同一目录下的同步名称无法缩小目录列表。增量传输仍会用到完整的本地临时包、重建空间和锁定备份。缓存中可能有私密数据。

SHA-256 有助于发现损坏。能改写整个仓库的人也可能替换历史。上述普通仓库没有端到端加密或独立作者签名，需限制读写权限并保留仓库之外的可恢复副本。

使用实验性的[加密 SSH 仓库](ENCRYPTED_REPOSITORY.zh-CN.md)时，远端使用另一种文件封装。仅在解密后的可信临时目录使用本页的检查和恢复命令。不要把普通文件与加密文件混放。

## 复现实验

在 100 篇各 4 KiB 的合成笔记中加入一件 64 MiB 附件，随后 7 次各替换同一篇开头的一个汉字。用相同内容分别生成完整包和分块版本，按新增文件的逻辑长度计数。

| 仓库新增量 | v1 完整包 | v2 清单与块 |
| --- | ---: | ---: |
| 初次发布 | 67,177,165 B | 67,178,549 B |
| 随后 7 次合计 | 470,249,026 B | 496,904 B |

在这组数据下，后续新增量下降约 99.89%。其中行块新增 486,439 B，清单新增 10,465 B，附件新增 0 B。删除临时源文库后，8 个版本均能从仓库独立还原，附件与文库摘要一致。缺块和坏块均被拒绝。本次小文库的行流只产生一个块，收益主要来自复用大附件。此比例不能用于预测其他文库的压缩率、实际流量或耗时。多块正文回归见[仓库测试](../crates/writer-store/tests/repository.rs)。

以下命令从项目根目录运行，使用临时构建副本，避免改动原工作区。构建完成后可删除打印出的临时目录。[实验程序](research/probes/product_repository.rs)仅操作合成数据。

```bash
work=$(mktemp -d)
printf '%s\n' "$work"
cp -R Cargo.toml Cargo.lock apps crates xtask vendor "$work/"
mkdir -p "$work/crates/writer-store/examples"
cp docs/research/probes/{product_repository,sync_probe}.rs "$work/crates/writer-store/examples/"
(cd "$work" && cargo run --release --locked -p writer-store --example product_repository)
```

以下命令分别运行工作区测试、一万篇笔记的发布模式测试和Linux 桌面测试。桌面测试使用隔离文库与模拟的 SSH 或 rclone 命令，需要 Xvfb、xdotool、Pillow、D-Bus 和可用的图形驱动。可传入 `--xvfb` 和 `--icd` 指定 Xvfb 程序与 Vulkan 驱动清单。最后一项为模拟 rclone 和 SSH 各实际等待 5 分钟。多分支测试还需要 Python 的 dbus 与 gi 模块来模拟私有文件选择器。真实主机的登录、休眠、网络与 OAuth 授权需在接入时另测。

```bash
cargo test --locked --workspace
cargo test --release --locked -p writer-store --test r3_scale -- --ignored
cargo build --release --locked -p writer
python3 -B tests/desktop/drive.py target/release/writer
python3 -B tests/desktop/sync_conflicts.py target/release/writer
python3 -B tests/desktop/sync_branches.py target/release/writer
python3 -B tests/desktop/ssh_sync.py target/release/writer
python3 -B tests/desktop/tiles.py target/release/writer
python3 -B tests/desktop/sync_after_save.py target/release/writer
python3 -B tests/desktop/sync_leave.py target/release/writer
python3 -B tests/desktop/sync_resume.py target/release/writer
```
