<img src="apps/writer/assets/sanxiu.svg" width="88" alt="散修的小绿瓶图标">

# 散修 Sanxiu

**个人学习中心 · 自选课题，读懂之后用出来。**

「散修」的名字源自《凡人修仙传》，取独立求学、博采众长的意思。图标取意于韩立的小绿瓶，瓶身上一对展开的书页化作叶片，托起一滴凝露。

## 今天可以做什么

散修是一款本地学习笔记应用，可在 Linux 上使用，也可在 Apple Silicon Mac 上[构建和试用 DMG](docs/acceptance/macos.zh-CN.md)。新建课题后，把原文放进「资料」，在「笔记」里用自己的话讲一遍，隔天到「练习」里换个例子试试。三个组都可以自由编辑，支持分屏对照、标注、标签和全文检索。

按 `Ctrl+N` 新建笔记，`Ctrl+O` 搜索文库，`Ctrl+4` 打开笔记侧栏，`Ctrl+.` 进入沉浸模式。笔记自动保存。`Ctrl+6` 打开导出预览，支持 Markdown、纯文本、HTML、RTF 和 EPUB 3。在 macOS 上，这几个快捷键使用 `⌘` 代替 `Ctrl`。按 `F10` 可在「更多操作」里找到文库备份、导出和偏好设置。

按 **Ctrl+Shift+S**（macOS 上为 **⇧⌘S**）打开[文库同步](docs/VAULT_SYNC.zh-CN.md)。让一台能通过 SSH 访问的 Mac mini、Linux 主机保存仓库（或在本机使用 `file://` 路径）。首次手动绑定后，默认在保存并停笔约 5 秒后尝试发布，启动和闲置 5 分钟再回来时会检查新稿。换机前请核对「远端已确认」。不同笔记上的独立编辑可以合并，同篇有分歧时能预览并保留两份。换机时请复制完整仓库，或[导出可单独恢复的快照](docs/VAULT_SYNC.zh-CN.md#离线恢复和迁移)。

![散修浅色工作区，产品设计课题下的笔记与右侧大纲、标签](docs/learning/figures/workspace-light.png)

[深色界面](docs/learning/figures/workspace-dark.png) · [沉浸模式](docs/learning/figures/workspace-dark-immersive.png) · [编辑和恢复](docs/EDITOR.zh-CN.md) · [功能盘点和数据升级](docs/LEARNING_ADJUSTMENTS.zh-CN.md)

首次打开旧文库时，散修会先在文库内创建并验证迁移备份，再为每篇有效笔记生成 Markdown 阅读副本。编辑器继续使用完整原稿。外部工具可通过 `writer read-note <ID>` 或 `writer read-note <ID> --json` 只读获取一篇已保存笔记，详见[接口与权限边界](docs/LEARNING_ADJUSTMENTS.zh-CN.md#agent)。

## 当前开发计划

按[多设备笔记开发清单](docs/DEVELOPMENT_TASKS.zh-CN.md)推进。先解决写入安全、备份空间和自动交接，再验证 Omarchy 与 macOS，完善附件、历史恢复和笔记迁移。[三机试用评估](docs/research/THREE_DEVICE_READINESS.zh-CN.md)记录了已复现的问题和测试结果。

### 网页剪藏与离线精读 · Linux 受限试用

打开「资料收件箱」或按 F10。可保存自有原文和图片、断网阅读、划线、选句引用到笔记，再从笔记回查原版。可选装 [Chromium 扩展](extensions/capture/README.md)保存获准的普通网页。已识别的 X、微博和 Substack 页面仅存链接。打开后可点「补录正文与配图」分帖录入获准保存的内容，并保留原版和旧引文。资料留在本机，主动写进笔记的摘录随笔记同步。

[启动独立示例库](docs/learning/capture_trial/try.sh) · [试用入口与实测范围](docs/learning/CAPTURE_RELEASE.zh-CN.md) · [备份与迁移](docs/learning/CAPTURE_RECOVERY.zh-CN.md) · [C01–C20 开发计划](docs/learning/CAPTURE_PLAN.zh-CN.md) · [验收手册](docs/learning/CAPTURE_ACCEPTANCE.zh-CN.md)

## 后续的学习中心方向

以下是计划中的学习流程，当前版本尚未接入 AI、社交平台采集或电子书阅读器。

AI 和 PDF 阅读待笔记体验完善后再评估。保留[多阶段路线图](docs/LEARNING_ROADMAP.zh-CN.md)与[剪藏和统一阅读的设计](docs/learning/CAPTURE.zh-CN.md)。在浏览器中可体验[资料收件箱](docs/learning/capture.html)和[后续读答样稿](docs/learning/prototype.html)。

1. **带着问题收集。** 把 X / Twitter、Substack、微博等来源的资料整理为统一的阅读版式，保留作者、原文链接和引用位置。
2. **边读边想。** 在 PDF 和 EPUB 上标注、记笔记。读前用 AI 梳理本章需要的背景，读后合上书，试着回答几个问题。
3. **让 AI 追问。** 根据回答从个人文库检索原文，请苏格拉底式导师围绕一个没说清的概念继续追问。遇到分歧时，回到原文核对。
4. **换个场景练习。** 例如，读完一篇讨论视觉层级的文章，尝试重新设计一个陌生应用的工具栏，解释每个取舍。下次复习从上次卡住的地方开始。

## 在 Linux 上运行

在仓库根目录构建。源码构建默认使用独立的开发环境，即使启用 `--release` 也是如此。工具栏会显示 **DEV**。开发环境和系统依赖见[开发指南](docs/DEVELOPMENT_GUIDE.zh-CN.md#gui)。

```bash
cargo build --locked --release -p writer
target/release/writer
```

如需先试用，可用下列命令在临时文库中启动。

```bash
demo=$(mktemp -d)
WRITER_DATA_DIR="$demo/vault" XDG_CONFIG_HOME="$demo/config" target/release/writer
```

日用版使用 `--features daily` 构建，沿用已选择的目录和原有的 `ulysses-rust`、`writer` 数据目录。开发版使用 `sanxiu-dev`，有独立的文库指针、同步绑定、Drive 凭据、偏好和缓存。可用 `SANXIU_PROFILE=dev` 或 `SANXIU_PROFILE=daily` 为单次启动选择环境。两个环境都接受 `WRITER_DATA_DIR` 显式指定文库，指向同一路径时会操作同一份笔记、附件与备份。已有目录允许其他用户访问时，先确认权限。详见[环境隔离与验证](docs/acceptance/profiles.zh-CN.md)。

### 安装桌面入口

在 Omarchy 等 Linux 发行版上优先使用[用户级安装、升级与回退](docs/acceptance/linux-install.zh-CN.md)。它从干净源码构建候选，核对桌面与终端版本，并保留上一版。下列手动安装与托管安装任选一种。

以下命令将程序和图标安装到当前用户的目录。桌面会话的 `PATH` 需要包含 `$HOME/.local/bin`。桌面入口直接启动应用，命令行用法见 `writer --help`。

```bash
cargo build --locked --release -p writer --features daily
install -Dm755 target/release/writer "$HOME/.local/bin/writer"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
id=io.github.kiscad.Sanxiu
install -Dm644 "apps/writer/packaging/$id.desktop" "$data/applications/$id.desktop"
install -Dm644 apps/writer/assets/sanxiu.svg "$data/icons/hicolor/scalable/apps/$id.svg"
for size in 128 512; do
  install -Dm644 "apps/writer/assets/sanxiu-$size.png" "$data/icons/hicolor/${size}x${size}/apps/$id.png"
done
```

[矢量图标](apps/writer/assets/sanxiu.svg) · [回归测试](tests/parity/README.md) · [更名前的 R3 交付记录](docs/R3_IMPLEMENTATION.zh-CN.md)
