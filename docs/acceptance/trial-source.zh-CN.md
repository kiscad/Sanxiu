# 把同一版散修带到 Omarchy 和 Mac

**先在独立的系统测试账号用合成文库试装。** Ubuntu 上的候选为 `d441e59`。两台新电脑各自在本机编译这个提交。Mac mini 如果仅保存 SSH 仓库，暂时不需要安装散修。测试仓库必须独立于所有本地文库。

## 复制和核对

从 Ubuntu 项目的 `artifacts/d441e59/` 复制以下三个文件，放到目标电脑的同一个空目录。只在自己的设备之间传送。

- `sanxiu-trial-source.tar.gz` 是约 13 MiB 的 Git 浅仓库，含当前候选和回退基线。它保留这两次提交的作者信息、已跟踪源码、资源、文档和测试数据，没有上游地址、开发机的 Git 配置、工作区改动或完整历史。
- `sanxiu-trial-source.sha256` 用于发现传输损坏。请用可信的原机记录另外核对下方摘要。
- `START.zh-CN.md` 为本说明。

压缩包 SHA-256 为 `fc39b74529f59e601131d8c0cce34e291a69d477a1a005ec97c10504149f6999`。在新目录中打开终端，Omarchy 用 `sha256sum -c sanxiu-trial-source.sha256`，Mac 用 `shasum -a 256 -c sanxiu-trial-source.sha256`。摘要相符后执行以下命令。任一步报错即停止。

```bash
tar -xzf sanxiu-trial-source.tar.gz
git clone --no-local --no-recurse-submodules ./sanxiu.git sanxiu
cd sanxiu
git fsck --strict --no-dangling
git rev-parse HEAD origin/baseline
git status --porcelain
```

两个提交应按以下顺序显示，最后一条命令应无输出。

```text
d441e594d41d0d251f9b403a3089336f8138335e
bdd05eae7519785c751533b3eadc0fd922e03945
```

## 构建与试用

以下命令在刚克隆的 `sanxiu` 目录执行。源码包不含编译器和 Cargo 依赖缓存。首次构建可能要联网获取锁定依赖。构建输出和验收文件都放在源码树之外，防止清洁检查把它们识别为本地改动。

| 电脑 | 准备与构建 | 后续验收 |
| --- | --- | --- |
| Omarchy | 参考 `docs/acceptance/linux-install.zh-CN.md` 安装依赖。运行 `python3 -B apps/writer/packaging/linux.py preflight` 和 `python3 -B apps/writer/packaging/candidate.py build ../linux -j 3` | 在原生 Hyprland 比对终端和启动器、中文输入、快捷键、真实显卡及多屏 |
| Mac 写作端 | 使用原生终端和 Python。参考 `docs/acceptance/macos.zh-CN.md` 准备 SDK，运行 `python3 -B apps/writer/packaging/mac_check.py build ../mac -j 3` | 检查 Finder 与终端、⌘ 键、菜单、Dock、中文输入和刚输入即退出 |

两个新候选的 `release.json` 均应显示 `daily`、上述第一个提交和源码 ID `6a11b2f0403f1c46dfdb2cab3de34fb04441fb2ad1faf43ec74cf1118cab3abf`。单机运行 `python3 -B apps/writer/packaging/candidate.py verify ../linux` 或将目录改为 `../mac`。收集三份候选后将三个目录一并传给 `verify`。不同平台的可执行文件摘要可以不同。

**升级和回退单独演练。** 需要旧版时，用 `git worktree add --detach ../baseline origin/baseline` 创建独立旧版源码，在那个目录执行 `python3 -B apps/writer/packaging/candidate.py build ../old -j 3`。回到新版源码目录，按 `docs/acceptance/updates.zh-CN.md` 使用新版安装器和两份本机产物，在测试账号验证旧版 → 新版 → 旧版 → 新版。回退只切换应用，恢复文库另用保留的备份。

**跨机按顺序做。** 先按 `docs/acceptance/device-trials.zh-CN.md` 记录本机，再按 `docs/acceptance/repository.zh-CN.md` 核对专用 SSH 仓库。按 `docs/acceptance/machines.zh-CN.md` 先跑 Ubuntu 与 Omarchy，双机通过后加入 Mac。试用报告和截图保留在各自独立目录。任一端笔记、历史、附件或回退结果不一致时停止接入正式文库。
