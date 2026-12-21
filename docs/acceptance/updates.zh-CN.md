# T49　离线签名包与受控回退

[发行脚本](../../apps/writer/packaging/release.py)只处理本机文件。它不联网、不上传、不定时更新，也不打开笔记文库。请从已核对的代码副本运行脚本，独立确认签名公钥指纹。仅拿到更新包和随附公钥，无法证明发布者身份。首次领取时应通过另一可信途径取得公钥和预期源码提交。

## 生成与核对

先从同一干净提交生成[对应系统架构的本机候选](profiles.zh-CN.md)。仅为自己构建和审核过的候选签名。每个渠道和架构使用递增序号。开发渠道 `dev` 对应开发环境，稳定渠道 `stable` 仅接受日用环境的正式三段版本号。渠道名说明升级策略，不能代替实机验收。

以下示例的 `key` 是发行者专用的 OpenSSH Ed25519 私钥路径，旁边有对应的 `.pub`，不复用同步仓库登录密钥。接收设备只需要 `pub` 公钥，永远不要传输私钥。使用支持 `ssh-keygen -Y` 的系统 OpenSSH。

```bash
release=apps/writer/packaging/release.py
python3 -B "$release" sign "$candidate" "$package" --channel stable --sequence 1 --private-key "$key"
python3 -B "$release" verify "$package" --channel stable --trusted-key "$pub" --expect-commit "$commit"
```

ZIP 中包含候选文件和签名清单。清单绑定版本序号、渠道与完整 SHA-256 清单，包括可执行文件、源码档案、提交、版本报告与桌面资源。脚本仅允许已知文件、无压缩 ZIP 和至多 2 GiB 的包，按固定文件名写入私有临时目录，校验期间不执行包中程序。当前策略只接收数据库格式 1 至 2、写入格式 2、仓库格式 1 至 2。格式变更时停止安装，另行评估迁移和恢复路径。

## 安装、升级与回退

退出应用，准备独立可恢复的文库副本。先检查系统包管理器和 PATH，已由系统或 Homebrew 安装时沿用原渠道。脚本使用用户目录，不接管非托管文件或覆盖其他命令。Linux 用户若已使用 T20 安装，第一次先对**当前版本的原始签名包**运行 apply。Mac 需空闲的 `~/Applications/Sanxiu.app` 和 `~/.local/bin/writer` 入口。独立安装的现有 .app 不会被自动替换。开发环境对应 `Sanxiu Dev.app` 与 `writer-dev`。

```bash
python3 -B "$release" apply "$package" --channel stable --trusted-key "$pub" --expect-commit "$commit"
python3 -B "$release" apply "$next" --channel stable --trusted-key "$pub" --expect-commit "$next_commit"
python3 -B "$release" rollback "$package" --channel stable --trusted-key "$pub" --expect-commit "$commit"
# T33 在每次切换后打开、核对、关闭并采集，完成 rollback 采集后再执行下一行
python3 -B "$release" apply "$next" --channel stable --trusted-key "$pub" --expect-commit "$next_commit"
```

[更新器](../../apps/writer/packaging/update.py)在 `~/.local/lib/sanxiu/<环境>` 持久保存公钥、已接受的序号上限和安装文件摘要。校验归档和安装内容后切换同一个 `current` 链接。低序号包不能用 apply 重放，版本号降低也会被拒绝。请自行保留此前的签名包。rollback 仅接受刚才被替换的已登记旧版本，必须重新验签，回退程序不会还原笔记内容。回退后仍可重新应用已登记的最新包。Linux 卸载保留签名信任记录。改变签名公钥必须另行核对，脚本不会自行信任新密钥。此机制假设本机用户账户和本地信任记录安全。

### 中断后怎样继续

Linux 和 Mac 的命令行与桌面入口都指向 `current`。切换前在同一目录记录原有的 `previous`。如果安装进程被强制终止，下次安装器获得锁后会先恢复上版指针。若 `current` 已切换成功，则只清理临时记录。这个机制处理进程中断和可恢复的文件操作错误，尚未验证整机突然断电。

先运行 `"$HOME/.local/bin/writer" --version` 核对实际构建。若旧程序仍在运行，先彻底退出。目标版本尚未生效时，带上同一份签名包和公钥重试原命令。已经生效时无需再做一次回退。请勿手工移动 `current`、`previous` 或删除信任记录。

### Mac 原生复测

日用渠道首次安装、升级、回退后分别执行下列检查，记录每次的源码与构建标识。开发渠道将应用名改为 `Sanxiu Dev.app`，命令改为 `writer-dev`。

```bash
python3 -B - <<'PYMAC'
from pathlib import Path
import subprocess

home = Path.home()
app = (home / "Applications/Sanxiu.app").resolve(strict=True)
cli = home / ".local/bin/writer"
if not cli.samefile(app / "Contents/MacOS/writer"):
    raise SystemExit("Finder 与 CLI 版本不一致")
subprocess.run(["/usr/bin/codesign", "--verify", "--strict", app], check=True)
subprocess.run([cli, "--version"], check=True)
PYMAC
open -R "$HOME/Applications/Sanxiu.app"
```

从 Finder 双击应用，核对 F12 诊断中的构建标识与终端输出，并确认通过原程序创建的临时中文笔记仍可打开。每次切换前用 ⌘Q 退出。目标机器仍需验证 Gatekeeper、Finder 与 Dock 是否都能启动切换后的版本。

## 2026-12-22 验收

Ubuntu x86_64 的打包测试 15 项通过，包含临时签名密钥、截断和损坏的传输、错误公钥、改写载荷和校验和、错误渠道、架构和格式、序号重放、非托管入口及损坏回退副本。另在临时 HOME、Xvfb、独立 D-Bus、lavapipe 下通过两个真实 Linux 候选的签名安装演练。终端与桌面进程依次匹配 `01425f0300a68269c673`、`4fc8103d6aa511118bc5`、`01425f0300a68269c673`。升级和回退后读取中文笔记一致，卸载后数据库字节未变。

```bash
python3 -B -m unittest discover -s tests/packaging -v
python3 -B tests/desktop/install_linux.py "$old" "$new" --signed --xvfb "$xvfb" --icd "$icd"
```

追加故障测试时，Linux 子进程在切换链接前后直接退出，验证第一次升级中断、回退中断、已提交后的恢复和签名包重试。Mac 测试用临时 Ed25519 密钥实际签发和校验两份 ZIP，模拟 Apple 工具、平台和可执行程序，在临时 HOME 内生成、安装和回退应用包。覆盖切换与清理同时失败、损坏签名、回退副本缺少执行权限、文件被改写及已有独立应用。核对两处入口为同一文件、临时笔记内容不变。

目标 Mac 上仍需验证原生构建、Finder 和 CLI、Gatekeeper、真实回退。Mac 本地临时签名不能代替 Developer ID 签名和公证。目前不提供对外分发包。Omarchy 实机、系统包管理器实际接管与外部分发流程也未验收。
