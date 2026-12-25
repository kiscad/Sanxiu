# T31 仓库容量和传输试验

在 Ubuntu x86_64 上以 release 构建实测协议和存储代码，使用独立临时目录与合成数据。可用正式应用测试目标复跑。万篇试验使用进程内文件仓库。列表试验将合成的 NUL 分隔结果通过子进程送入实际 SSH 接收与解析路径。两者均未连接真实 SSH 服务器。

```bash
export RUST_FONTCONFIG_DLOPEN=1
cargo test --release --locked -p writer --bin writer repository_scale -- --ignored --nocapture
cargo test --release --locked -p writer --bin writer repository_listing_scale -- --ignored --nocapture
```

先对一篇笔记逐次编辑，保存 128 个历史版本并逐次发布。随后加到 10,000 篇，新增正文每篇 1,024 字节，并导入三个独立的 4 MiB + 8 KiB 二进制附件。在此后每个请求上增加 25 ms 延迟，上传成功两次后和下载成功三次后分别模拟断线。两端均手动重试。表中空间和传输量单位均为字节。

| 阶段 | 毫秒 | 请求 | 列表流量 | 发出 | 接收 | 服务端复核 | 临时空间采样峰值 | 仓库增加 | 仓库总量 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 128 次发布合计 | 3097 | 560 | 5301510 | 1356931 | 0 | 0 | 35969 | 1356931 | 1356931 |
| 上传中断 | 3588 | 4 | 61406 | 119719 | 0 | 0 | 13407540 | 119719 | 1476650 |
| 续传 | 4045 | 35 | 131575 | 13227674 | 0 | 119719 | 17538331 | 13227674 | 14704324 |
| 空库接收中断 | 107 | 4 | 33732 | 0 | 123393 | 0 | 36479 | 0 | 14704324 |
| 重试并应用 | 6799 | 32 | 67464 | 0 | 13227674 | 0 | 111372277 | 0 | 14704324 |
| 改一行上传 | 3600 | 11 | 136547 | 156717 | 0 | 13191061 | 26428759 | 156717 | 14861041 |
| 接收一行修改 | 9565 | 8 | 68822 | 0 | 156717 | 0 | 111372557 | 0 | 14861041 |
| 无变化 | 30 | 1 | 34411 | 0 | 0 | 0 | 0 | 0 | 14861041 |

- 上传中断后，原分支头不变。重试复用先前已传块。接收中断后，空库摘要不变。重试后逐一校验三个附件，两台设备在单篇修改往返后摘要一致。
- 列表按 SSH 的 `./文件名\0` 计费。收发只计快照与数据块，服务端复核只计复用文件的字节数，未计 SSH 协议、校验命令和连接建立。首次选择前的预览独立执行，不计入流量。重复文本便于压缩，附件为固定内容，不能据此推算真实资料的压缩率。
- 约每 5 毫秒统计独立 TMPDIR 内可见的文件长度，不含本地文库、附件、缓存、备份和仓库本身。短时文件和无目录项文件可能低估。即使只改一行，接收端仍需完整重建和校验，临时空间明显大于本次网络增量。
- 列表含 178,481 个合法对象名，共 16,777,214 字节，距 16 MiB 上限还差 2 字节，读取解析耗时 173 ms。再加一项后共 16,777,308 字节，53 ms 后拒绝，未返回部分列表。按目录计算，多个同步名共享此限制。

## 完整归档与切换

用[离线迁移流程](../VAULT_SYNC.zh-CN.md#归档迁移重新绑定)处理混合 v1/v2 仓库，两台模拟写作端改用新地址，旧地址的绑定未复用。双方重新校验后，接续原分支发布并接收，保留附件。另测两个同步名、三个分支头、最新分支整文件丢失、等长数据块损坏、符号链接与目标已存在，异常均被拦截。真实 CLI 在独立 HOME 中执行归档、验证、迁移、对照、恢复，摘要与源库一致，未创建活动文库。SSH 服务器之间的复制步骤留待真实设备验收。

```bash
cargo test --locked -p writer --bin writer repository
cargo test --locked -p writer --test recovery_cli
```

## T32 非交互 SSH 仓库预检

可用 `writer check-ssh 别名:/仓库绝对路径` 在各写作端主动验证已有目录。初次主机密钥的人工核对、权限和脱机处理见[使用说明](../VAULT_SYNC.zh-CN.md#以-mac-mini-为例)。

本次在 Ubuntu 上用真实 OpenSSH 客户端连接仅监听 `127.0.0.1` 随机端口的临时 Paramiko 服务，独立生成主机和客户端密钥，使用专用 `-F` 配置、独立 known_hosts 和临时主目录。测试未用现有 SSH 凭据，也没有连接外部主机。

| 已实测 | 结果 |
| --- | --- |
| 可信列表为空、主机密钥改变、客户端私钥不匹配 | 三次均拒绝，可信列表不变，没有回退到交互登录 |
| 正确的本机别名、无 agent 的独立测试密钥 | 非交互进入私有目录，读写、摘要、硬链接、文件系统余量通过 |
| 0750、0500、文库下的仓库目录 | 分别提示其他用户可访问、拒绝写入、拒绝文库嵌套 |
| 本地 shell 夹具 | 仓库内另有文库时拒绝。BSD 命令仿真在没有 df 时报告余量未知。校验错误或禁止硬链接会失败，正常和异常均清除测试目录 |

[本机复测](local-2026-12-22.zh-CN.md)的 SSH 回环八项通过，其中新增一项使用真实 OpenSSH 初始化加密标记，拒绝覆盖，再从空配置导入密钥。当时应用测试目标 `vps::` 常规 15 项通过，列表规模用例单独通过。

**含空格路径复测。** 修复前，`Test Account/Library/Application Support` 在启动 SSH 前就会被拒绝。修复后，`vps::` 常规 16 项通过。新增 BSD 参数夹具覆盖目录创建、列举、上传、整批校验、下载及显式预检，强制使用 `stat -f %Lp` 解析 0750 权限，检查 `df -Pk` 返回的可用空间。真实 OpenSSH 回环的主目录、凭据及仓库路径均含空格。分别以 `/bin/sh` 和 zsh 5.9 执行收到的原始命令，两轮各通过八项检查及 `--contract` 传输测试。另在带空格的临时目录中通过九项明文及加密仓库、归档、恢复和轮换相关测试。

回环脚本依赖 Python 的 Paramiko 模块和系统 OpenSSH 客户端。加 `--zsh` 需要安装 zsh。CLI 预检只在 Linux 上运行，macOS 发行版固定使用 `/usr/bin/ssh`，脚本会拒绝该用法。两平台的 Rust 测试目标均可传入 `--contract`，由测试代码显式指定临时 SSH 配置和已知主机文件。此处仅实测了 Linux，macOS 仍待原生验证。

```bash
cargo test --locked -p writer --bin writer vps::
cargo build --locked -p writer
python3 -B tests/sync/ssh_loopback.py target/debug/writer
python3 -B tests/sync/ssh_loopback.py target/debug/writer --zsh
```

**实机覆盖范围。** Ubuntu 和 MacBook 已通过 Tailscale 连接 Omarchy 上的普通仓库，完成[三机接力、重建和离线恢复](relay-2026-12-24.zh-CN.md)。Mac mini 作为仓库机的场景仍待测试。分别在正常登录、锁屏、睡眠、唤醒、重启后尚未登录及再次登录的状态运行预检，记录可达性、超时和恢复时间。兼任写作端时从本机别名复验。用独立文库测试发布、接收、离线修改、唤醒后重试与离线恢复。

## T39 整库恢复界面

在隔离 HOME 的 GPUI 测试窗口中实际调用文库备份面板和路径选择回调，从仓库列表校验、导出独立包，移除原仓库后重新选择独立包，取消一次，拒绝非空的当前文库，再恢复到新目录。只有选择「打开恢复的文库」后才切换，新文库摘要与源快照相同，原库正文不变。另测两个分支独立展示、缺少块时给出提示并允许恢复其余完好分支、独立包在选择后被替换时停止。系统文件选择器响应由 GPUI 测试平台提供，未实测各桌面系统的原生弹窗。

```bash
cargo test --locked -p writer --bin writer -- browse_repository browser_keeps history::
```

## T40 历史标题和日期查找

存储测试覆盖改名后查旧标题、按备份时间筛选、比较两份同名但内容不同的附件、包含废纸篓的备份、彻底清除原笔记后恢复、分页、损坏数据库和失效的恢复请求。GPUI 测试在未打开笔记的状态下输入旧标题与 UTC 日期，定位已删除的备份笔记。预览含正文、附件名称与摘要，恢复到收件箱后 ID 不同，附件完整，原笔记未重建。完整存储测试 118 项通过，另 2 项压力测试按默认设置跳过。应用历史面板与整库恢复 6 项通过。

```bash
cargo test --locked -p writer-store --test backup_notes
cargo test --locked -p writer --bin writer -- history:: browse_repository
```

## T50 仓库契约

[共用试验](../../apps/writer/src/sync/protocol/tests/contract.rs)对同一组操作运行五种组合。每次都从空仓库开始，上传首个块后取消，确认没有发布半成品。重试后让第二台写作端接收并核对摘要。在最后一次新鲜度检查与实际提交之间插入第二次发布，确认两个分支都保留并可独立合并。尝试覆盖同名文件必须失败。随后篡改附件块但保留长度，验证审计和后续发布均失败，历史不变。最后用事先导出的独立包恢复文库，核对摘要和附件原始字节。

- 本地目录、SSH 命令夹具、rclone 命令夹具三项在默认测试中通过。
- 使用真实 OpenSSH 9.6p1 客户端和仅回环可见的临时 Paramiko 服务通过。服务器仅接受测试密钥，客户端只使用临时 SSH 别名和已生成的主机公钥。
- 使用 rclone v1.76.0 的本地目录 alias 通过。实际执行列举、校验、上传和下载，显式使用临时配置并清空继承环境。未进行 OAuth 授权，也未验证真实 Google Drive 的配额、重名处理或并发一致性。
- 以上采用同一份应用测试程序。当前没有新增仓库适配器。

```bash
export RUST_FONTCONFIG_DLOPEN=1
cargo test --locked -p writer --bin writer contract::
SANXIU_CONTRACT_RCLONE="$(command -v rclone)" cargo test --locked -p writer --bin writer real_rclone_contract -- --ignored
test_binary=$(cargo test --locked -p writer --bin writer --no-run --message-format=json |
  python3 -c 'import json,sys; print(next(m["executable"] for m in map(json.loads,sys.stdin) if m.get("executable") and m["target"]["name"]=="writer" and m["profile"]["test"]))')
python3 -B tests/sync/ssh_loopback.py "$test_binary" --contract
```
