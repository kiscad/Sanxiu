# macOS 原生构建与验收

## T23　构建环境

[原生检查脚本](../../apps/writer/packaging/mac_check.py)区分依赖检查和本机执行。可在任意开发机执行 `python3 -B apps/writer/packaging/mac_check.py inspect --offline`，查看 Apple Silicon 和 Intel 的锁定依赖图。要验证一台 Mac，请在该机的原生终端准备 Git、Python 3、Rust/Cargo、macOS SDK、Clang 与 libclang，使用同一份干净提交。

```bash
out=$(mktemp -d)
python3 -B apps/writer/packaging/mac_check.py build "$out/mac" -j 3
python3 -B apps/writer/packaging/candidate.py verify "$out/mac"
```

脚本拒绝在 Linux、Rosetta 转译进程或 Rust 主机架构不符时宣告成功。依次核对 SDK、Clang、SQLite、ThorVG 所用的 dotLottie 与 bindgen、GPUI、Metal 和着色器特性，在临时文库运行核心、存储、应用与启动测试，再生成同提交的本机日用候选。构建成功后 `mac-check.json` 保存系统、工具链、各组测试数、版本与无连接诊断结果，`release.json` 和 `SHA256SUMS` 用于候选比对。

### 已验证和待验证

2026-12-21 在 Ubuntu x86_64 复核。两个 Mac 目标的依赖图均选择 GPUI Apple 和 macOS 0.3.16、rusqlite 0.39.0、libsqlite3-sys 0.37.0、dotlottie-rs 0.1.62、bindgen 0.72.1 和 objc2-metal 0.3.2，已启用 runtime_shaders。跨目标 `cargo check --locked --offline -p writer-core --lib --target aarch64-apple-darwin` 通过。对 writer-store 的同一检查在编译 SQLite 时停止，当前 Linux 的 cc 不支持 `-arch` 和 `-mmacosx-version-min`。原生构建入口在本机拒绝执行，未产生伪造候选。

尚缺目标 Mac 的编译、测试与运行记录。依赖图和核心跨目标检查不能证明任一架构的桌面端可用。图形和输入实测请另记录终端与 Finder 启动、系统版本、真实显示与输入法、中文预编辑和候选窗、Retina、触控板、分屏、多屏、文件选择、睡眠和唤醒结果。

## T24　Finder 应用和命令行

在通过上面原生检查的 Mac 上，使用本机生成且来源可信的候选包。运行下列命令会在新的目标目录生成 App，可选择建立指向包内同一可执行文件的 CLI 链接。省略 `--link-cli` 即可保留已有 CLI。目标应用、命令或悬空链接已存在时不会覆盖。以下验收仅在独立测试账号与临时文库进行。

```bash
python3 -B apps/writer/packaging/mac_bundle.py "$out/mac" "$out/Finder" --link-cli > "$out/mac-bundle.json"
"$HOME/.local/bin/writer" --version
"$HOME/.local/bin/writer" doctor
open -R "$out/Finder/Sanxiu.app"
```

[打包脚本](../../apps/writer/packaging/mac_bundle.py)核对候选校验和及本机架构，按照 [Apple 应用包结构](https://developer.apple.com/documentation/bundleresources/placing-content-in-a-bundle)生成 Info.plist、十种图标尺寸与可执行文件。脚本执行本机临时签名和严格校验，再在临时 HOME 和精简 PATH 下比对版本并运行诊断。签名会改写文件，报告分别记录签名前后 SHA-256。本地临时签名不证明分发者身份，也未办理公证。报告包含安装路径，对外分享前请脱敏。

| 环境 | Finder / CLI | 应用标识 | 新安装的默认根目录 |
|---|---|---|---|
| 日用 | Sanxiu.app / writer | io.github.kiscad.Sanxiu | `~/Library/Application Support/Sanxiu` |
| 开发 | Sanxiu Dev.app / writer-dev | io.github.kiscad.Sanxiu.Dev | `~/Library/Application Support/Sanxiu Dev` |

每个根目录下分别使用 `Vault` 和 `Settings`。已有 `~/.config/ulysses-rust`、`~/.local/share/ulysses-rust` 或更早的 `writer` 文库时沿用旧位置，保留配置指针、文件身份与同步绑定，不搬移正文。多份候选文库并存且无显式选择时沿用启动歧义检查。绝对 XDG 目录和显式 `WRITER_DATA_DIR` 保持有效。Finder 不一定继承终端设置的变量，需要两端一致时在应用内选择文库并核对实际路径。

Mac 字体选择器使用 [Core Text](https://developer.apple.com/documentation/coretext/ctfontmanagercopyavailablefontfamilynames%28%29) 查询字族及中英文、等宽覆盖。SSH 使用系统 `/usr/bin/ssh` 和继承的 `SSH_AUTH_SOCK`。仅在实际 SSH 操作且该变量缺失时，最多等待 500 毫秒查询用户 launchd，并仅传入绝对 Unix 套接字路径。OpenSSH 仍可通过自己的配置指定 IdentityAgent。诊断只检查当前环境，不启动 SSH 或查询 launchd。可选 rclone 在绝对 PATH 目录、用户本地 bin 以及 [Homebrew 默认目录](https://docs.brew.sh/Installation) 中查找，未安装时无需为本地写作或 SSH 安装。

### 验收边界

2026-12-21 Ubuntu 上通过 152 项相关 Rust 测试，覆盖隔离目录、旧路径保留、模拟代理套接字与超时、可选 rclone 发现、SSH 本地替身以及 CLI。Core Text 独立模块以 Apple Silicon 为目标通过 `cargo check --tests`。运行 `python3 -B -m unittest discover -s tests/packaging -v` 通过 9 项，包括 3 项使用替身工具的 Mac 打包测试。Linux 上执行原生打包被拒绝，没有生成应用。

待在目标 Mac 完成原生构建、图标和签名校验、Finder 双击及终端启动比对。核对 F12 中的版本、环境、源码与构建标识，验证中文输入与字体回退。分别在无 rclone 和安装 rclone 的环境下用临时文库写作，使用授权的测试 SSH 仓库实测代理、断网恢复和同步，记录两种入口的差异。以上目标机结果仍未验证。
