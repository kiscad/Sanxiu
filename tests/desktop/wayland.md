# 嵌套 Wayland 与 Fcitx5 验证

> 下文保留开发期间的阶段构建及复现方法。[最终发布版验收](../../docs/R3_IMPLEMENTATION.zh-CN.md)与[桌面记录](../../docs/r3-evidence/desktop.json)已覆盖该流程。 随后的 Sway 1.10.1 验证捕获并测量了 12 个候选框。

2026-12-15 在 Ubuntu 24.04 x86_64 上用 [wayland.sh](wayland.sh) 完成 24 次 SQLite 检查，关窗两次均正常退出。验证对象为 `b9ca037` 上的本地开发构建，release 二进制的 SHA-256 为 `fa6d628ccfa11156806a67a0f6b6a4faecbf56855e506a7000796a01867d014f`。测试机使用 Sway 1.9、wlroots 0.17.1、Fcitx5 5.1.7、中文拼音 5.1.3、Vulkan llvmpipe 及软件合成。

本次启用独立 Xvfb 托管 Sway 窗口。每个会话均由 Xvfb 自动选择未用显示编号。Sway 配置禁用 XWayland。Writer、Fcitx5、grim 仅获得私有 Wayland socket，未设置 DISPLAY。Sway 树中应用窗口为 xdg_shell。Writer 和 Fcitx5 分别使用 `zwp_text_input_v3` 和 `zwp_input_method_v2`。D-Bus、HOME、文库、XDG 配置和运行目录均独立。禁用云拼音，使用内置样稿和合成文本。

## 实测结果

| 操作 | 可核对的结果 |
| --- | --- |
| Ctrl+N 后键入 abc，切换拼音输入 nihao | 预编辑时仍为修订 3。空格提交后修订 4，新增两个汉字 |
| 继续输入 zhong 后 Esc | 正文和修订与提交后相同 |
| Ctrl+O 搜索，Esc 后正文输入 y。Ctrl+, 打开偏好，键入 zx，Esc 后正文输入 z | 两个弹层中的输入均未修改正文。返回正文两次分别落盘为修订 5、6 |
| 点击脚注，输入 nihao，空格后 Ctrl+Enter | 草稿修订 7，确认后修订 8。独立脚注正文为“你好”，父稿只增加对象锚点 |
| 新行按 /、五次向下、回车，第一格输入 zhongwen，空格提交，Tab 后输入 x | 确认前为修订 11，Ctrl+Enter 后修订 12。前两格内容分别为“中文”和 x |
| 切换 Sway 工作区再返回，直接按 e | 捕获 wl_keyboard.leave 及 enter，正文有新增字符，修订 13 |
| 输出缩放 100% → 125% → 150% → 200% → 100% | 物理窗口 1360×840。对应逻辑宽高为 1360×840、1088×672、906×560、680×420、1360×840。客户端收到的 preferred_scale 依次为 120、150、180、240、120。每次缩放均核对正文及对象未变 |
| 拼音提交“文字”，切回英文，按 q 后立即 Ctrl+W，再打开 | 同一文库修订 15。最后一个字符、脚注及两格表格内容均在，编辑器中可见光标及两个对象 |
| 首轮构建 8c406636 顶栏图标空白，换新构建复测 | 复测截图中左侧栏、列表、新稿、搜索和右侧工具图标均可见 |

**仍待验证**　脚注与表格预编辑时，客户端上报的光标矩形均落在各自编辑框内。Fcitx5 请求候选窗 surface 并提交绘制，但本次 grim 截图未捕获候选列表，无法据此判定列表可见性和定位。未验证真实硬件显示、原生桌面会话、XWayland、其他合成器、跨应用剪贴板、无障碍读屏及 GPU 帧时间。此项独立于 xtask 的无显示重放。

## 如何复跑

准备 Xvfb、Sway、swaymsg、grim、xdotool、Fcitx5 和拼音、fcitx5-remote、dbus-run-session、Python 3、CJK 字体、Mesa 软件 Vulkan 驱动。本轮缺少的 Sway 和动态库从 Ubuntu 本机软件源清单获取，按清单 SHA-256 校验后仅解包至临时目录，未安装到系统。可用 `WAYLAND_TEST_PATH` 提供完整工具搜索路径，`WAYLAND_TEST_LIB` 指定临时共享库目录，`WAYLAND_TEST_ICD` 指定 Vulkan ICD 路径。

```bash
CARGO_PROFILE_DEV_DEBUG=0 RUST_FONTCONFIG_DLOPEN=1 cargo build --release --locked -p writer
bash tests/desktop/wayland.sh target/release/writer
```

脚本按受测布局点击坐标、选择斜杠菜单，使用默认拼音词库。布局、默认词库或修订模型改变时先核对首个差异和截图。固定等待用于分隔操作及拍照，耗时不用于衡量交互性能。脚本输出证据目录，自动删除专用临时用户配置及原始协议日志。仅对合成数据运行。

本轮本地证据在 `artifacts/b9ca037/wayland-fa6d628c.24tGB9/`，包含 25 张截图、`protocol.txt` 脱敏协议事件、`checks.tsv` 阶段与修订及对象数、`scale.tsv` 实际缩放与逻辑尺寸、`writer.sha256` 和 `SHA256SUMS`。在该目录下运行 `sha256sum -c SHA256SUMS` 可复核 29 个文件。产物目录由 Git 忽略，每次复跑单独生成。

| 文件 | 本轮 SHA-256 |
| --- | --- |
| preedit.png | 72466bed1e2f864db80bf20ae6ffe6aa50165ae6cf5263f733c40c2559646181 |
| footpre.png | 16e31eaae6af09edc091f79b1f0994533d9b94ec09d329e8be5e71898ffbd153 |
| tablepre.png | 4b351e96b9854f3e0a80c67e2914512c55a49519c706f5bb92eea4e5758b40a8 |
| factor-2.png | d13885d0e57f149b7edd3145e87dd34a4005d7a2d648d90cfada9132148b0752 |
| reopen.png | 8db3c5d9b2792573b110bd678202c1ceb4c938198b39f693baa18037a71f11e3 |
