# macOS 原生构建与验收

## T23　构建环境

[原生检查脚本](../../apps/writer/packaging/mac_check.py)区分依赖检查和本机执行。可在任意开发机执行 `python3 -B apps/writer/packaging/mac_check.py inspect --offline`，查看 Apple Silicon 和 Intel 的锁定依赖图。要验证一台 Mac，请在该机的原生终端准备 Git、Python 3、Rust/Cargo、macOS SDK、Clang 与 libclang，使用同一份干净提交。

在干净的仓库根目录执行以下命令。实测使用 Rust 1.100.1。最后一条命令会打印可在 Finder 打开的 DMG 路径。

```bash
out=$(mktemp -d) &&
  python3 -B apps/writer/packaging/mac_check.py build "$out/mac" -j 3 &&
  python3 -B apps/writer/packaging/mac_dmg.py "$out/mac" "$out/Sanxiu-$(uname -m).dmg"
```

如果构建时 Homebrew LLVM 报 `dyld` 加载失败，或 bindgen 找不到 libclang，可在当前终端选用 Xcode 工具链后重试。原有 PATH 仍可用于查找 Cargo 等开发工具。

```bash
export PATH="/usr/bin:/bin:/usr/sbin:/sbin:$PATH"
export CC=/usr/bin/clang CXX=/usr/bin/clang++ AR=/usr/bin/ar
unset CPPFLAGS CXXFLAGS LDFLAGS LIBRARY_PATH CFLAGS CPATH
export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
export LIBCLANG_PATH="$(dirname "$(xcrun --sdk macosx --find clang)")/../lib"
```

脚本按 [Apple 的 Rosetta 检查方法](https://developer.apple.com/documentation/apple-silicon/about-the-rosetta-translation-environment/)直接查询当前 Python 进程。明确处于转译模式、返回异常值或查询失败时停止，系统缺少该查询项（`ENOENT`）按 Apple 文档视为原生。脚本同时比对 Rust、Cargo 和本机架构，拒绝指向其他架构的 `CARGO_BUILD_TARGET`。每次测试显式指定本机目标，候选的编译目标也须与其一致。

核对 SDK、Clang、SQLite、ThorVG 所用的 dotLottie 与 bindgen、GPUI、Metal 和着色器特性后，在临时文库运行核心、存储、字体、应用与启动测试。脚本核对逐项通过记录与结果汇总，并要求关键用例实际通过，包括 Core Text、Finder 与 CLI 路径、Dock 重开、文库租约与恢复。其他用例通过无法抵消这些用例缺失或被忽略。若重命名关键测试，请同步维护 `mac_check.py` 中的 `REQUIRED_TESTS`。

构建成功后 `mac-check.json` 保存系统、工具链、各组测试数、关键用例清单、版本与无连接诊断结果，`release.json` 和 `SHA256SUMS` 用于候选比对。

### 已验证和待验证

2026-12-21 在 Ubuntu x86_64 复核。两个 Mac 目标的依赖图均选择 GPUI Apple 和 macOS 0.3.16、rusqlite 0.39.0、libsqlite3-sys 0.37.0、dotlottie-rs 0.1.62、bindgen 0.72.1 和 objc2-metal 0.3.2，已启用 runtime_shaders。跨目标 `cargo check --locked --offline -p writer-core --lib --target aarch64-apple-darwin` 通过。对 writer-store 的同一检查在编译 SQLite 时停止，当前 Linux 的 cc 不支持 `-arch` 和 `-mmacosx-version-min`。原生构建入口在本机拒绝执行，未产生伪造候选。

2026-12-22 在 Ubuntu 运行 `python3 -B tests/packaging/test_mac_check.py -v`，4 项测试通过。替身覆盖转译状态、查询失败、交叉目标、缺失用例及候选架构不符。另用已有的 Linux Cargo 输出复核，核心与存储 150 项通过记录可解析，应用测试因缺少 macOS 专有的 Finder 用例被拒绝。

2026-12-22 在 Apple Silicon 真机上通过原生检查。环境为 macOS 27.3、SDK 27.0、Apple Clang 21.0.0 和 Rust/Cargo 1.100.1。核心与存储通过 176 项、Core Text 通过 1 项、应用和命令行通过 230 项。测试文库目录和归档文件名已避开大小写冲突，路径断言按实际存储的规范路径比较，输入框全选按宿主系统选择快捷键。Intel Mac 尚未实测。

## T24　Finder 应用和命令行

计划在同一台 Mac 上持续升级与回退时，建议从首次安装就按[受控升级说明](updates.zh-CN.md#安装升级与回退)运行 `release.py apply`，它会自动创建 Finder 和命令行入口。下面的 `mac_bundle.py` 适合单独检查本机构建。两种方式共用默认命令名，已用 `--link-cli` 做过单独检查时，先确认链接和应用的归属，另存原有入口后再开始受控安装。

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

2026-12-22 在上述 Mac 上构建日用版 0.1.0，生成图标和 DMG。只读挂载后复制到临时 Applications 目录，推出镜像，校验应用签名、Info.plist 和版本。用包内 CLI 在临时文库写入带表情符号的中文笔记，经 `open -n` 启动安装副本，Core Graphics 检测到 1360 × 873 的可见窗口，正常退出后 CLI 仍能读回笔记。使用 `open -n -g` 后台启动时未检测到可见窗口。

仍需手动检查 Finder 双击、F12 版本信息、中文预编辑与候选窗、字体回退、Retina、多屏、触控板和睡眠唤醒。实际 SSH 和 rclone 同步、断网恢复也需另行验证。

### 安装本机试用 DMG

[镜像脚本](../../apps/writer/packaging/mac_dmg.py)校验候选包，为应用临时签名，再把应用和「应用程序」快捷方式写入只读压缩镜像。支持 `diskutil image create from` 的系统使用该命令，较早系统使用 `hdiutil create`。通过 `hdiutil verify` 后发布 DMG，并输出 SHA-256 和候选提交。可先在本机 APFS 或 HFS+ 目录生成镜像，再拷贝到移动盘。打包时需要符号链接和硬链接，已有的同名镜像会保留。

打开 DMG，把 Sanxiu 拖入「应用程序」，推出镜像后打开安装副本。若此前已用 `release.py apply` 安装，请继续使用受控升级，避免出现两个同名入口。镜像仅包含构建机的架构，未使用 Developer ID 签名或公证。

## T25　菜单、关闭与重开

在 Mac 上使用系统标题栏、应用菜单及「文件」「编辑」「视图」「窗口」「帮助」菜单。修改界面语言或快捷键后重建菜单。剪切、拷贝、粘贴和全选交给焦点所在的输入框或正文。常用命令沿用[可配置的命令表](../EDITOR.zh-CN.md#快捷键与平台差异)。

- `⌘W` 和红点请求关闭窗口。应用仍可通过 Dock 或「窗口 → 显示散修」恢复。已有窗口优先激活，最后一个窗口关闭后再启动会重新判断当前文库路径。
- `⌘Q` 和「退出散修」同时请求退出应用。只要写作窗口仍在，就先等待本机写入与退出前交接。输入法预编辑、子编辑器、未完成的导入或写入失败仍可阻止关闭。断网或同步暂停时可重试、仅存本机离开或按 Esc 留下，取消后恢复原焦点。
- 已经关闭全部窗口时可以直接退出。关闭请求不会通过固定计时器强行结束。强制结束进程、系统关机及在 Dock 上选择系统的退出项需要单独验证，不能据此保证经过相同的交接提示。

2026-12-22 以 Linux GPUI 模拟 Mac 运行 6 项菜单与退出测试，覆盖菜单文字和自定义快捷键、剪贴板焦点、保存后关闭、暂停交接后取消和继续编辑、命令面板上方的退出确认、窗口关闭回调、重复启动合并与重开。带 UI 库的回归合计 193 项通过，4 项忽略。

```bash
RUST_FONTCONFIG_DLOPEN=1 cargo test --locked --offline -j 3 -p writer --bin writer mac::tests::
RUST_FONTCONFIG_DLOPEN=1 cargo test --locked --offline -j 3 -p writer --bin writer -p writer-ui --lib
```

以上不是 AppKit 实机结果。仍需在 Mac 上核对菜单点击与实际按键、原生标题栏、Dock 重开和离线关闭。测试可用独立的临时文库与测试仓库，最后一段包含中文和一张截图，退出后从另一进程重新读取并核验。
