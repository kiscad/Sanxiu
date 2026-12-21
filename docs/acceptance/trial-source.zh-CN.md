# 把同一版散修带到 Omarchy 和 Mac

**先在独立的系统测试账号用合成文库试装。** 三台写作端各自在本机编译源码包中 `trial` 分支的同一提交。Mac mini 如果仅保存 SSH 仓库，暂时不需要安装散修。测试仓库必须独立于所有本地文库。

## 复制和核对

从 Ubuntu 项目的 `artifacts/<本轮提交短号>/` 复制以下三个文件，放到目标电脑的同一个空目录。只在自己的设备之间传送。

- `sanxiu-trial-source.tar.gz` 是约 13 MiB 的 Git 浅仓库，含当前候选和回退基线。它保留这两次提交的作者信息、已跟踪源码、资源、文档和测试数据，没有上游地址、开发机的 Git 配置、工作区改动或完整历史。
- `sanxiu-trial-source.sha256` 用于发现传输损坏。请与可信的原机验收记录独立核对压缩包摘要和两个提交号。
- `START.zh-CN.md` 为本说明。

在新目录中打开终端，Omarchy 用 `sha256sum -c sanxiu-trial-source.sha256`，Mac 用 `shasum -a 256 -c sanxiu-trial-source.sha256`。摘要相符后执行以下命令。任一步报错即停止。

```bash
tar -xzf sanxiu-trial-source.tar.gz
git clone --no-local --no-recurse-submodules ./sanxiu.git sanxiu
cd sanxiu
git fsck --strict --no-dangling
git rev-parse HEAD origin/baseline
git status --porcelain
```

两个提交依次为本轮新版 `trial` 和旧版 `baseline`，最后一条命令应无输出。请使用包含 `reapply` 阶段的试用工具，旧版源码树仅用来构建旧程序。可执行 `python3 -B tests/sync/machine_trial.py capture --help` 核对。

## 构建与试用

以下命令在刚克隆的 `sanxiu` 目录执行。源码包不含编译器和 Cargo 依赖缓存。首次构建可能要联网获取锁定依赖。构建输出和验收文件都放在源码树之外，防止清洁检查把它们识别为本地改动。

| 电脑 | 准备与构建 | 后续验收 |
| --- | --- | --- |
| Omarchy | 参考 `docs/acceptance/linux-install.zh-CN.md` 安装依赖。运行 `python3 -B apps/writer/packaging/linux.py preflight` 和 `python3 -B apps/writer/packaging/candidate.py build ../linux -j 3` | 在原生 Hyprland 比对终端和启动器、中文输入、快捷键、真实显卡及多屏 |
| Mac 写作端 | 使用原生终端和 Python。参考 `docs/acceptance/macos.zh-CN.md` 准备 SDK，运行 `python3 -B apps/writer/packaging/mac_check.py build ../mac -j 3` | 检查 Finder 与终端、⌘ 键、菜单、Dock、中文输入和刚输入即退出 |

两个新候选的 `release.json` 均应显示 `daily`、上述第一个提交和与 Ubuntu 本轮候选相同的应用源码 ID。单机运行 `python3 -B apps/writer/packaging/candidate.py verify ../linux` 或将目录改为 `../mac`。收集三份候选后将三个目录一并传给 `verify`。不同平台的可执行文件摘要可以不同。

## 双机升级和三机交接

A 为 Ubuntu，B 为 Omarchy，C 为 macOS。D 是三台机器中任一台上的独立恢复目录。完整演练中 A、B 都要构建两个版本。C 只在单独验证 Mac 更新时需要旧版。

1. 在 A、B 的 `sanxiu` 目录执行 `git worktree add --detach ../baseline origin/baseline`，再执行 `(cd ../baseline && python3 -B apps/writer/packaging/candidate.py build ../old -j 3)`。试用工具、签名和安装脚本全程从 `sanxiu` 新版目录运行。
2. 在独立测试账号按 `docs/acceptance/updates.zh-CN.md` 准备本机原始签名包，旧版序号 1、新版序号 2。不要先在空账号登记新版。若已独立验证旧 → 新 → 旧 → 新，先用已登记的旧包执行 `rollback`，不要清空信任记录。安装和桌面按 `docs/acceptance/device-trials.zh-CN.md` 留存记录。
3. 按 `docs/acceptance/repository.zh-CN.md` 核对独立空仓库。旧版要求第一处仓库使用不含空格的绝对路径。按 `docs/acceptance/machines.zh-CN.md` 初始化并逐阶段采集，升级期间停止改稿并保留独立备份。

| 阶段 | 各端使用的版本 | 采集内容 |
| --- | --- | --- |
| `joined`、`dual` | A、B 用旧版 | 加入、接力和离线双改 |
| `upgrade` | A、B 用新版 | 首次升级，确认试用数据保持原样 |
| `rollback` | A、B 回到旧版 | 核对原程序和同一份文库 |
| `reapply` | A、B 再次应用各自原先的新版签名包 | 重新打开并采集，程序必须和本机首次升级一致 |
| `turns`、`archive`、`moved` | A、B 保持新版，C 以同一源码的 Mac 新版加入 | 三机接力、冲突和迁仓 |
| `restored`、`continued` | D 用所在主机刚验收的同一新版 | 离线恢复与继续写作 |

先汇总双机 10 份报告，通过后再让 Mac 加入。完整验收包含这 10 份和后续 11 份，共 21 份。保留试用报告、截图和备份。任一端笔记、历史、附件或回退不一致时停止接入正式文库。
