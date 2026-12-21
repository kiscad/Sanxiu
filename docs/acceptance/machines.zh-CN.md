# T33、T34 多机试用与离线恢复

**当前结论**　2026-12-22 在 Ubuntu 24.04 x86_64 完成单机预演。Ubuntu 与 Omarchy 双机、加入 macOS 的三机、真实 Tailscale 中断与换机仍待验收。请先用合成文库走完全程，遇到正文不符、历史或附件缺失、回退失败、空间异常增长时，保留各端现场，暂停接入正式笔记。

## 三台电脑各做什么

| 角色 | 环境和操作 | 本机「偏好设置 → 通用 → 摘要行数」 |
| --- | --- | --- |
| A | Ubuntu，唯一创建仓库的一端，负责汇总结果 | 1 |
| B | Omarchy，加入并发起第一次接力，三头分支选 B 稿 | 3 |
| C | macOS，等双机通过后加入，负责删改中的编辑和换仓后的首次发布 | 4 |
| D | 任意一台电脑上的第四个空目录，断网后恢复，始终不绑定仓库 | 保持默认 |

在各端准备同一干净提交的[本机候选](profiles.zh-CN.md)、Python 3.9 以上、[试用工具](../../tests/sync/machine_trial.py)及其同目录的[合成夹具](../../tests/sync/machine_trial.bundle)。先核对[系统安装与桌面会话](linux-install.zh-CN.md)、[Mac 启动](macos.zh-CN.md)及[SSH 主机指纹和权限](../VAULT_SYNC.zh-CN.md#用-ssh-文件仓库)。仓库机可以是 Mac mini、Linux 或 NAS。本轮只用专用的空目录和普通 SSH 仓库。加密仓库另走密钥恢复流程。

A 运行一次 `python3 -c 'import secrets; print(secrets.token_hex(8))'`，把 16 位试验码交给其他端，**同步名称也填这个试验码**。每台电脑从同一份源代码的根目录运行以下命令。在 `read` 时粘贴 A 生成的试验码并按回车。将角色和二进制路径换成实际值，保持同一终端或记下工作目录。整轮重测时新建工作目录、仓库和试验码。

```bash
umask 077
read -r code
role=A
writer=/absolute/path/to/writer
trial=tests/sync/machine_trial.py
work=$(mktemp -d "$HOME/sanxiu-trial.XXXXXXXX")
root="$work/$role"
python3 -B "$trial" init "$root" "$role" "$code" --writer "$writer"
```

核对各机输出的 `source` 相同，`profile` 为 `daily`，`mode` 为 `release`。不同平台的 `build` 和程序散列可以不同。只有 A 导入六篇合成笔记并新增一篇试验码笔记。B、C 从新环境开始，D 直接跳到恢复。每一轮都用第一条命令打开，完成操作、保存并完全退出后用第二条采集。按下面两表替换阶段名，报告存到文库之外。

```bash
python3 -B "$trial" open "$root" --writer "$writer"
phase=joined
python3 -B "$trial" capture "$root" "$phase" --writer "$writer" --output "$work/$phase-$role.json"
```

采集和恢复时请用 `--output` 指向支持硬链接的本机目录，目标文件必须位于试验配置目录外，且尚不存在。工具仅在写完后发布一份权限为 0600 的新报告。不要使用 `>` 重定向到报告文件，Shell 会在工具启动前清空旧文件。复测同一阶段时换个文件名，汇总时每个阶段和角色只选一份。

工具只为子进程设置独立 HOME、XDG 目录、临时目录和文库路径。只有 `open` 会打开可联网的桌面端。系统 OpenSSH 仍可能使用当前账号的 SSH 配置和代理。不要在试用窗口切换到正式文库。关闭自动同步和 SSH 定时同步，以下步骤手动发起同步。每个需要打开应用的阶段均通过 `open` 重新启动。升级或回退后使用当前安装入口，路径变化时先更新 `writer`。完整比较会检查各阶段启动记录和实际二进制，单独执行新版的 `--version` 不算已试用新版。除明确指定的操作外，不改动夹具笔记、附件、收藏、关键词和历史。只输入表中指定的标记，保留原文，标记之间可加空格或换行，不加其他文字或标点。

## T33 双机

| 采集阶段 | 两端操作 |
| --- | --- |
| `joined` | A 把名为「废纸篓」的笔记移到废纸篓，不清空。按[首次交接](../VAULT_SYNC.zh-CN.md#第一次交接)创建仓库。B 加入同一版本。各自设置摘要行数，打开附件并检查「试用」关键词。 |
| `dual` | B 在「接力」写入 `B0` 并发布，A 接收。两端离线，分别在「双改」原文前加 `DUAL-A ` 和 `DUAL-B `。A 先发布，B 再同步并选「两份都保留」。A 接收后两机均应看到两份。 |
| `upgrade` | 双机停止改稿，保存完整副本。按[升级与回退](updates.zh-CN.md)各自升级到同一个新源码版本，核对实际启动的程序并打开试用文库，退出后采集。 |
| `rollback` | 双机回退到原程序，打开、检查并退出。采集后与前两轮比较。回退程序不应回退笔记。 |

将两端的 8 份 JSON 汇到新的 `reports` 目录，运行 `python3 -B "$trial" compare --full two reports/*.json`。任何阶段也可以单独运行 `python3 -B "$trial" compare reports/joined-*.json`。单轮比较只核对本轮数据，不能确认升级与回退。以下三机步骤使用回退后的基线程序。

## T34 三机、迁仓和灾难恢复

| 采集阶段 | 操作 |
| --- | --- |
| `turns` | C 从空文库加入并设置摘要行数。A、B、C 依次向「接力」追加 `A1`、`B1`、`C1`。每人先接收上一稿，写完再发布。最后三端接收。 |
| `archive` | A 离线删除「删改」，C 离线在其原文前加 `EDIT-C `。A 先发布，C 再同步并保留两份。确认原稿在废纸篓、副本可编辑，B 接收。三端从这一共同版本离线，分别在「三头」原文前加 `HEAD-A `、`HEAD-B `、`HEAD-C `。同时手动发布，出现三个分支时先核对并导出其他稿，选 B 稿，所有端收敛后退出并采集。 |
| `moved` | 全部停写，按[归档、迁移、回读校验和重新绑定](../VAULT_SYNC.zh-CN.md#归档迁移重新绑定)保留完整密封归档，将仓库复制到另一主机。断开旧主机，三端改用新地址和原试验码。C 在「接力」加入 `MOVE-C`，A、B 接收。三端退出采集。 |
| `restored` | 断开新主机，确认各端离线仍能阅读和保存本地稿，手动同步应明确失败。用新目录初始化角色 D，保持断网，按下方命令恢复迁仓前的归档。D 应看到 B 稿，且不含迁仓后才新增的 `MOVE-C`。 |
| `continued` | D 离线打开恢复文库，在「接力」加入 `OFFLINE-D`，保存退出，重开确认仍可读，再退出采集。 |

同时开始不保证同时发布。若只有两头或顺序发布，记录为未复现，保留结果，在新的共同版本下重试。重试前确保三端「三头」正文只剩原文。**三次顺序保存无法通过三头检查**。若需要稳定复现，使用下方的单机测试控制三份目录的可见时机，现场记录仍须单列。

D 的 `init` 与前面相同，使用相同试验码和基线程序。将完整密封归档放在 D 目录外，保留校验清单和所有对象。先执行恢复，再执行续写。

```bash
archive=/absolute/path/to/archive
python3 -B "$trial" restore "$root" "$archive" --writer "$writer" --output "$work/restored-D.json"
python3 -B "$trial" open "$root" --writer "$writer"
# 写入后退出，再打开核对并退出
python3 -B "$trial" open "$root" --writer "$writer"
python3 -B "$trial" capture "$root" continued --writer "$writer" --output "$work/continued-D.json"
```

汇总双机和三机共 19 份阶段报告，运行 `python3 -B "$trial" compare --full three reports/*.json`。保留 `restore` 输出的原始报告，它包含三份分支验证结果。验证器检查完整归档、唯一汇合头和同一父版本的三个子版本，逐个恢复到新的临时文库，核对三份标记，最后才恢复 D。缺块、缺分支、归档与恢复摘要不符均会中止。

## 证据边界与复跑

- 报告含试验码、系统类别、架构、程序和源码版本、按本轮试验码计算的本机文库代号、内容摘要、计数、本机可用空间与文库占用估计。占用按已分配块统计，同一硬链接只计一次，文件系统共享块可能重复计入。对比各轮增长，另记录远端容量。报告不含笔记正文、原始文库 ID、主机名、绝对路径、SSH 别名或密钥。
- 摘要按 v1 的 16 张持久表计算，排除本机窗口、缓存和偏好。另查初稿、关键词、收藏、附件引用、废纸篓和关键文本，并用 `writer verify-vault` 校验实际附件。采集要求编辑器已退出。只接受格式 2 文库和这套合成数据。计算摘要前会检查试验码、笔记数量、当前正文及废纸篓内容。恢复前还会核对归档是否只含本轮试验的快照。
- **禁止混入真实资料。** 这些检查不能识别历史记录或元数据中的全部敏感信息。即使撤销输入，旧内容仍可能影响摘要。发现误录时停止同步和分享报告，换全新的试验码、仓库和文库重测。
- 报告不能证明实际物理机器数量、Omarchy 桌面、Tailscale 路由、手工操作顺序、升级包签名或主机已离线。请同时记录各端系统版本、窗口环境、实际停机与改址时点、版本 ID、异常和处理结果。B 同时核对 Arch 系统标识和 [Omarchy 安装版本](https://github.com/basecamp/omarchy/blob/master/bin/omarchy-version)，使用 `OMARCHY_PATH`，未设置时检查默认安装路径。Mac 要从原生终端运行原生 Python。D 必须使用 A、B、C 其中一台的基线构建。三机现场必须另验输入法、睡眠唤醒和默认桌面入口。
- 本次[单机测试](../../apps/writer/src/sync/protocol/tests/machines.rs)两项通过。三组临时文库与配置经过接力、双改、删改和三头冲突，生成 14 份快照、13 个对象、1 个最终分支。校验迁移副本后撤掉旧路径，新仓接力后再断开新路径。离线写入未推进共同版本。选中与未选中分支都能恢复并继续写作，重开后正文、附件和历史保持完整。本机光标、最近列表、栏宽和字数目标各自保留。
- [报告测试](../../tests/sync/test_machine_trial.py)首次五项通过。模拟报告用于检验漏项、混用文库、版本不符和回退错误。真实 Ubuntu 调试程序用于夹具恢复、只读采集、占用锁、损坏附件及偏好检查。将实际仓库预演交给脚本离线恢复后，恢复和续写两次摘要都与 Rust 完全一致。[两版签名候选升级回退](updates.zh-CN.md)另有独立验收。此次没有使用真实文库、SSH 凭据或远端。

```bash
cargo build --locked -p writer --bin writer
export SANXIU_TRIAL_WRITER="${CARGO_TARGET_DIR:-$PWD/target}/debug/writer"
cargo test --locked -p writer --bin writer -- sync::protocol::tests::machines
python3 -B -m unittest discover -s tests/sync -p 'test_machine_trial.py' -v
```

本轮核对工具已改用第 2 版报告，请勿混用旧报告。新增反例覆盖普通 Arch 伪作 Omarchy、Rosetta、跨系统构建标识混用、升级中途更换架构、重复启动记录和采集程序与启动程序不一致。Ubuntu 使用已核对的 `bdd05ea` 候选和合成数据复跑，其他平台身份检查使用模拟输入。复核时还重现了两处问题。原采集器会为夹具内意外新增的笔记计算摘要，原命令重跑失败时会清空旧报告。修订后 13 项报告测试通过，覆盖混入私稿、正文与废纸篓夹杂其他文字、错用文库或归档、重复采集和悬空链接。双机与三机单机预演均复跑通过。

夹具是 1156 字节的独立 v1 包。默认跳过的 `export_machine_trial_fixture` 仅供维护者写入新的绝对路径，需设置 `SANXIU_TRIAL_OUTPUT` 并显式运行忽略测试。重新生成会改变版本 ID 和时间，需同步更新脚本的 `FIXTURE_DIGEST`。
