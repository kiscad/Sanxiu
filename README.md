<img src="apps/sanxiu/assets/sanxiu.svg" width="88" alt="散修的小绿瓶图标">

# 散修 Sanxiu

**个人学习中心 · 自选课题，读懂之后用出来。**

「散修」的名字源自《凡人修仙传》，取独立求学、博采众长的意思。图标取意于韩立的小绿瓶，瓶身上一对展开的书页化作叶片，托起一滴凝露。

---

## 核心学习工作流

散修是一款本地优先的跨平台学习与写作桌面应用（支持 Linux 与 Apple Silicon macOS）。新建课题后，把原文放进 **「资料」**，在 **「笔记」** 里用自己的话讲一遍，隔天到 **「练习」** 里换个例子做出来。三个分组均可自由编辑，围绕日常深度学习提供完整闭环：

- **工作区与编辑**：分屏对照、双栏大纲、标注与引文、标签管理、全文检索、自动保存与历史恢复。
- **富媒体与技术排版**：原生 LaTeX 数学公式、Mermaid 图表、代码块高亮与交互式表格。
- **多格式导出**：按 `Ctrl+6`（macOS 为 `⌘6`）打开导出预览，支持 **Markdown、纯文本、HTML、RTF 与 EPUB 3**。
- **网页剪藏与离线精读**：内置资料收件箱，配合可选的 [Chromium 扩展](extensions/capture/README.md)离线保存原文与图片、划线摘录并回查出处。
- **外部工具只读接口**：可通过 `sanxiu read-note <ID>` 或 `sanxiu read-note <ID> --json` 安全读取已保存笔记。

常用快捷键（macOS 使用 `⌘` 代替 `Ctrl`）：`Ctrl+N` 新建笔记 · `Ctrl+O` 搜索文库 · `Ctrl+4` 笔记侧栏 · `Ctrl+.` 沉浸模式 · `Ctrl+6` 导出预览 · `Ctrl+Shift+S`（`⇧⌘S`）多机同步 · `F10` 更多操作（备份、导出与偏好设置）。

![散修浅色工作区，产品设计课题下的笔记与右侧大纲、标签](docs/learning/figures/workspace-light.png)

[深色界面](docs/learning/figures/workspace-dark.png) · [沉浸模式](docs/learning/figures/workspace-dark-immersive.png) · [编辑与恢复](docs/EDITOR.zh-CN.md) · [数学公式](docs/EQUATIONS.zh-CN.md) · [大纲导航](docs/OUTLINE.zh-CN.md)

---

## 纯 Rust 动图与分步矢量图

为了更好承载技术原理演示与 AI Agent 生成的可视化图解，散修完全基于纯 Rust 渲染管线内建了两类动态图解能力（零外部运行时依赖）：

- **Animated WebP / APNG / GIF 帧级播放器**：在笔记内原生解码并播放动图，支持**暂停 / 播放、逐帧步进、倍速切换与全屏查看**。
- **Step-SVG 分步矢量图**：解析带 `data-step` / `data-label` 属性的 SVG 文件，按步骤交互式高亮或逐层展开状态流转与架构演进，尤其适合由 AI Agent 直接生成技术原理分步图解。

---

## Tailscale 局域网 P2P 同步

散修采用去中心化的 **Tailscale / 局域网 P2P 同步**，设备之间直接发现、配对并同步文库，无需额外部署中继或依赖第三方云盘。

- 在应用内按 **`Ctrl+Shift+S`**（macOS 上为 **`⇧⌘S`**）打开同步面板，查看本机设备信息、配对口令与发现的 Tailscale / 局域网对端设备。
- 不同笔记上的独立编辑自动合并；同一篇笔记产生分歧时可预览并保留双份，避免覆盖丢失。
- 也提供完整的命令行工具，方便在常驻机器（如 Mac mini 或局域网主机）上作为无头节点运行：

```bash
sanxiu sync-daemon [--port PORT]   # 启动无头 P2P 同步守护进程（适用于常驻主机）
sanxiu sync-now                    # 立即与所有已启用对端执行一次同步
sanxiu sync-status                 # 查看本机设备 ID、配对口令、已配对节点与 Tailscale 扫描结果
```

---

## 多平台安装与内置自更新

所有正式版本均通过 [GitHub Releases](https://github.com/kiscad/Sanxiu/releases) 自动构建并附带 **Ed25519 签名校验**，客户端内置自更新机制。详细发布与签名说明见 [发布流水线与自动更新指南](docs/RELEASE_AND_UPDATES.zh-CN.md)。

### Linux（Ubuntu 24.04+ / Omarchy & Arch Linux）

**方式一：用户态托管安装（推荐，支持应用内一键更新与回退）**

```bash
curl -fsSL https://github.com/kiscad/Sanxiu/releases/latest/download/install.sh | bash
```

**方式二：发行版系统包**

- **Ubuntu 24.04+（`.deb`）**：
  ```bash
  sudo apt install ./sanxiu_<version>_amd64.deb
  ```
- **Omarchy / Arch Linux（`.pkg.tar.zst`）**：
  ```bash
  sudo pacman -U ./sanxiu-<version>-1-x86_64.pkg.tar.zst
  ```

### macOS（Apple Silicon）

1. 从 GitHub Releases 下载 `sanxiu-v<version>-macos-arm64.dmg`，将 `Sanxiu.app` 拖入 `/Applications` 或 `~/Applications`。
2. 首次启动前解除一次浏览器下载隔离标记：
   ```bash
   xattr -dr com.apple.quarantine /Applications/Sanxiu.app
   ```

### 内置自更新（Ed25519 验签）

发现新版本时，可直接在应用界面点击「更新并重启」，或在终端运行：

```bash
sanxiu update check      # 检查新版本并验证 Ed25519 发布签名
sanxiu update apply      # 下载、验签并原地更新
sanxiu update rollback   # 回退至上一版本
```

---

## 源码构建与运行

在仓库根目录执行构建（开发环境与系统依赖详见 [开发指南](docs/DEVELOPMENT_GUIDE.zh-CN.md)）：

```bash
cargo build --locked --release -p sanxiu
target/release/sanxiu
```

### 环境隔离与数据目录

源码默认构建使用独立的 **开发配置（`dev`）**（即使开启 `--release`），工具栏会标识 **DEV**，与日常文库、同步状态、偏好及缓存完全隔离；日用构建使用 `--features daily`：

```bash
# 构建日用版
cargo build --locked --release -p sanxiu --features daily

# 通过环境变量单次切换运行配置
SANXIU_PROFILE=dev target/release/sanxiu
SANXIU_PROFILE=daily target/release/sanxiu

# 使用临时独立文库试用（SANXIU_DATA_DIR 向下兼容旧环境变量 WRITER_DATA_DIR）
demo=$(mktemp -d)
SANXIU_DATA_DIR="$demo/vault" XDG_CONFIG_HOME="$demo/config" target/release/sanxiu
```

更多配置隔离、Linux 桌面安装与 macOS 打包细节见 [环境隔离与验证](docs/acceptance/profiles.zh-CN.md)、[Linux 安装与回退](docs/acceptance/linux-install.zh-CN.md) 与 [macOS 构建说明](docs/acceptance/macos.zh-CN.md)。

---

## Workspace 架构速览

仓库采用清晰的 7-Crate Rust Workspace 划分：

| Crate | 路径 | 职责 |
| :--- | :--- | :--- |
| **`sanxiu`** | [`apps/sanxiu`](apps/sanxiu) | 桌面应用入口、CLI 命令分发、窗口壳层、剪藏集成与打包脚本 |
| **`sanxiu-core`** | [`crates/sanxiu-core`](crates/sanxiu-core) | 领域模型、文库事务、全文检索、筛选规则与学习统计 |
| **`sanxiu-store`** | [`crates/sanxiu-store`](crates/sanxiu-store) | 本地文件文库与 SQLite 索引、附件编目、备份恢复与环境隔离 |
| **`sanxiu-export`** | [`crates/sanxiu-export`](crates/sanxiu-export) | Markdown / 纯文本 / HTML / RTF / EPUB 3 导出与格式互换 |
| **`sanxiu-sync`** | [`crates/sanxiu-sync`](crates/sanxiu-sync) | Tailscale / 局域网 P2P 发现、配对鉴权、增量同步与冲突合并 |
| **`sanxiu-updater`** | [`crates/sanxiu-updater`](crates/sanxiu-updater) | GitHub Releases 清单拉取、Ed25519 验签、原子更新与回退 |
| **`sanxiu-ui`** | [`crates/sanxiu-ui`](crates/sanxiu-ui) | 基于 GPUI 的编辑器、公式/Mermaid 渲染、动图帧播放器与 Step-SVG 视图 |

---

## 更多文档

- [开发指南](docs/DEVELOPMENT_GUIDE.zh-CN.md) · [开发清单](docs/DEVELOPMENT_TASKS.zh-CN.md) · [学习中心路线图](docs/LEARNING_ROADMAP.zh-CN.md)
- [网页剪藏设计](docs/learning/CAPTURE.zh-CN.md) · [剪藏试用说明](docs/learning/CAPTURE_RELEASE.zh-CN.md) · [剪藏备份与迁移](docs/learning/CAPTURE_RECOVERY.zh-CN.md) · [启动独立示例库](docs/learning/capture_trial/try.sh)
- [功能盘点与数据升级](docs/LEARNING_ADJUSTMENTS.zh-CN.md) · [矢量图标](apps/sanxiu/assets/sanxiu.svg)
