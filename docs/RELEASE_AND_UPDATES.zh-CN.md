# Sanxiu 发布流水线与自动更新指南

本文说明如何通过 GitHub Actions 自动编译并发布 **Ubuntu 24.04+**、**Omarchy（Arch Linux）** 与 **macOS（Apple Silicon）** 安装包，以及如何配置 Ed25519 发布签名密钥以启用应用内自动更新。

## 1. 首次配置 Ed25519 发布密钥

Sanxiu 客户端使用内置的 Ed25519 公钥校验 `latest.json.sig`，防止更新清单被篡改。在首次正式发版前只需执行一次：

```bash
python3 -B apps/writer/packaging/publish_release.py keygen ~/.config/sanxiu-release-key.pem
```

1. 将命令输出的 **32 字节公钥十六进制字符串** 填入 `apps/writer/src/updater.rs` 的 `RELEASE_PUBLIC_KEY_HEX` 常量中并提交。
2. 在 GitHub 仓库 `kiscad/Sanxiu` → **Settings → Secrets and variables → Actions** 中新增 Repository Secret：
   - 名称：`SANXIU_RELEASE_SIGNING_KEY`
   - 值：`~/.config/sanxiu-release-key.pem` 的完整 PEM 内容。
3. 妥善保管本地私钥文件，**切勿提交到仓库**。

## 2. 发起新版本发布

1. 更新根 `Cargo.toml` 中的 `[workspace.package] version`（例如 `0.2.0`）。
2. 提交并推送对应语义化标签：
   ```bash
   git tag v0.2.0
   git push origin main v0.2.0
   ```
3. GitHub Actions（`.github/workflows/release.yml`）将自动：
   - 在 `ubuntu-24.04` 构建并产出：
     - `sanxiu-v0.2.0-linux-x86_64.tar.gz`（Ubuntu & Omarchy 通用用户态托管包）
     - `sanxiu_0.2.0_amd64.deb`（Ubuntu 24.04+ 系统包）
     - `sanxiu-0.2.0-1-x86_64.pkg.tar.zst` + `PKGBUILD`（Omarchy / Arch 系统包）
     - `install.sh`（Linux 一键用户态安装脚本）
   - 在 `macos-15`（Apple Silicon）构建并产出：
     - `sanxiu-v0.2.0-macos-arm64.dmg`（首次拖拽安装）
     - `sanxiu-v0.2.0-macos-arm64.tar.gz`（应用内自动更新包）
   - 生成并签名 `latest.json`、`latest.json.sig`、`SHA256SUMS`，自动创建 GitHub Release。

## 3. 各平台安装与后续升级

### Ubuntu 24.04+ & Omarchy（推荐：用户态托管安装，支持软件内无感一键更新与回退）
```bash
curl -fsSL https://github.com/kiscad/Sanxiu/releases/latest/download/install.sh | bash
```
安装后，后续发现新版本可直接在 Sanxiu 界面点击「更新并重启」，或在终端运行：
```bash
writer update check
writer update apply
writer update rollback   # 如需切回上一版
```

### Ubuntu 24.04+（系统 `.deb` 安装）
```bash
sudo apt install ./sanxiu_0.2.0_amd64.deb
```
后续在软件内检测到新版本时，可一键下载验签新 `.deb` 并通过系统授权弹窗（`pkexec`）或提示命令原地覆盖升级，无需手动卸载。

### Omarchy / Arch Linux（系统 `.pkg.tar.zst` 安装）
```bash
sudo pacman -U ./sanxiu-0.2.0-1-x86_64.pkg.tar.zst
```
同样无需手动卸载；软件内检测到新版本后会自动下载验签新包并引导原地升级。

### macOS（Apple Silicon）
1. 首次安装：下载 `sanxiu-v0.2.0-macos-arm64.dmg`，将 `Sanxiu.app` 拖入 `~/Applications` 或 `/Applications`。
2. 因无 Apple Developer 商业签名，首次通过浏览器下载的 DMG 需要解除一次隔离标记：
   ```bash
   xattr -dr com.apple.quarantine /Applications/Sanxiu.app
   ```
3. 后续更新：直接在 Sanxiu 界面点击「更新并重启」（或运行 `writer update apply`）。应用内自行下载解压的更新包不会触发浏览器 quarantine，可原地替换并重启。
