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
