# T20　Linux 用户级安装、升级和回退

在要使用的 Linux 电脑本机构建。无需 root、系统服务、专用 NAS 或 rclone。准备 Rust 与 Cargo、Git、Python 3、C/C++ 编译器、pkg-config、libclang、Fontconfig、Wayland/X11 和 XKB 库、Vulkan 加载器与对应的显卡驱动。需要 SSH 仓库时检查 OpenSSH 和密钥代理，需要中文输入时检查字体及 Fcitx5。脚本只报告环境，不会安装系统包或修改 shell 配置。

[安装脚本](../../apps/writer/packaging/linux.py)采用用户目录，使用[桌面入口规范的 Exec 参数转义](https://specifications.freedesktop.org/desktop-entry/latest/exec-variables.html)和 [XDG 用户数据位置](https://specifications.freedesktop.org/basedir/latest/)。安装前退出写作端，确认手中有独立的可恢复副本。安装器使用本地校验和防止损坏，不能验证第三方发布者身份。仅安装自己构建的候选。若需校验来源，请使用[签名包和受控回退](updates.zh-CN.md)。一旦登记签名安装，后续升级和回退都通过签名包进行。

```bash
python3 -B apps/writer/packaging/linux.py preflight
out=$(mktemp -d)
python3 -B apps/writer/packaging/candidate.py build "$out/linux" -j 3
python3 -B apps/writer/packaging/linux.py install "$out/linux"
python3 -B apps/writer/packaging/linux.py check
writer --version
```

- 默认日用版本的程序入口为 `~/.local/bin/writer`。开发环境在构建时加 `--profile dev`，程序名为 `writer-dev`，两个版本可共存。检查、回退、卸载开发版时同样加 `--profile dev`。
- `check` 会核对已安装文件、桌面启动路径、终端命令解析、图标和构建版本，再运行无副作用诊断。若终端命中其他程序，把 `$HOME/.local/bin` 放在 PATH 前面后复查。若已通过手工或系统包管理器安装同名程序，先核实并移走旧入口。脚本拒绝覆盖非托管文件。
- 重复安装新目录会通过一次链接切换同时更新命令、图标和桌面入口。历史程序保留在 `~/.local/lib/sanxiu/<环境>/versions/` 下。回退只切换应用版本。旧程序不支持新文库格式时，在独立目录恢复升级前备份，并单独保留新文库与后续编辑。详见[备份记录](backups.zh-CN.md)。
- 卸载前请退出应用。脚本会核验托管目录，只清理脚本创建的文件和链接。文库、设置、备份和同步凭据保持原位。

```bash
python3 -B apps/writer/packaging/linux.py rollback
python3 -B apps/writer/packaging/linux.py uninstall
```

## 试验结果

2026-12-21，在 Ubuntu x86_64 的临时 HOME、XDG、Xvfb、独立 D-Bus 与 lavapipe 下验证。环境检查发现 Fontconfig、Wayland、XKB、xcb、Vulkan、libclang、Fcitx5 和 OpenSSH。没有对任何实际仓库发起连接。

```bash
python3 -B tests/packaging/test_linux.py
python3 -B tests/desktop/install_linux.py "$old" "$new" --xvfb "$xvfb" --icd "$icd"
```

[安装边界回归](../../tests/packaging/test_linux.py)三项通过，包含两个环境并存、带空格目录、重复安装、错误校验和、非托管入口、PATH 冲突。另用[两个真实候选](../../tests/desktop/install_linux.py)调用 `gio launch`，从窗口进程核对可执行文件摘要与终端版本，结果如下。

| 阶段 | 构建 ID | 桌面进程 SHA-256 |
| --- | --- | --- |
| 安装 | `01425f0300a68269c673` | `073c92997cf259def15869c9185cde27e86b02d68e6650de1387dacd04db2617` |
| 升级 | `4fc8103d6aa511118bc5` | `8138f745f9c2b16e6039633ce47da80bc46ebc22befe52aa853bd82969640fd3` |
| 回退 | `01425f0300a68269c673` | 与首次安装相同 |

每次关闭后，均能读取最初创建的中文笔记。卸载后主数据库字节不变，命令和桌面入口已移除。Omarchy 上的本机构建、Hyprland、Fcitx5 预编辑、多屏和真实 GPU 尚待 T22 验收。
