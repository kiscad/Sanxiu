# T22、T26　实机验收记录

**当前状态为两台实机均待验证。** 本地验证的是[采集与核对脚本](../../tests/desktop/device_acceptance.py)的逻辑。虚拟显示器、模拟键盘、嵌套 Sway、测试替身和软件渲染结果请单独记录。

## 验收前

1. 使用独立测试账号与合成文库，安装已核对来源的本机 release 构建。两种入口分别从完全退出状态启动。终端设置的文库环境变量可能不会传入 Finder 或桌面启动器，先从界面确认路径一致且属于测试账号。
2. 在测试文库新建「换机演练」。输入“山间测试 abc 123”，粘贴合成截图。保留一份独立副本。只有在测试仓库已经配置好时才模拟断网，缺少条件的项目保持待验。
3. 获取该次启动的进程号。Linux 用系统监视器或启动终端返回的 PID。Mac 用活动监视器，确认是本次启动的 writer。后续命令在仓库根目录运行，使用同一个已安装的 CLI 链接。请在同一次系统开机内、同一个新建的输出目录采集完整一组。重启电脑或重测时新建目录，保留此前的记录。脚本运行该文件的 `--version`，请勿指向未知程序。

```bash
record=tests/desktop/device_acceptance.py
writer="$HOME/.local/bin/writer"
out=$(mktemp -d)
python3 -B "$record" capture --writer "$writer" --pid "$pid" --entry terminal "$out/terminal.json"
```

## Omarchy 与 Hyprland

从终端和桌面启动器各启动一次。在系统显示设置下切换缩放并移动窗口，每次等待布局稳定后采集，启动新进程时更新 `pid`。以下示例对应终端已采 125%，启动器再采 150% 和 200%。

```bash
python3 -B "$record" capture --writer "$writer" --pid "$pid" --entry launcher "$out/launcher-150.json"
python3 -B "$record" capture --writer "$writer" --pid "$pid" --entry launcher "$out/launcher-200.json"
```

采集器检查 Arch 系统标识及 [Omarchy 版本文件](https://github.com/basecamp/omarchy/blob/master/bin/omarchy-version)。自定义安装需设置 `OMARCHY_PATH`，缺省使用 `~/.local/share/omarchy`。随后比对可执行文件和进程，并使用 [Hyprland 的 hyprctl](https://wiki.hypr.land/configuring/core/advanced-configuration/using-hyprctl/) 查询对应窗口后端、尺寸、所在屏幕缩放和显示器数量。只收集匹配的窗口信息，不保存标题、显示器序列号或工作区名称。XWayland 的记录请另外归档。打开的 GPU 设备数量仅供排查。需手工记录真实显卡、驱动和渲染器证据，确认不是软件渲染。

使用 Fcitx5，在正文、脚注、表格和搜索框分别输入 `nihao`，观察候选位置并提交。接着输入 `zhong` 后取消。检查是否有漏字、重复输入、光标偏移或误触发系统快捷键。125%、150%、200% 各留一次对应窗口的原生采集。多屏操作至少留一次双屏连接时的记录。

## macOS

完全退出终端启动的应用后，从 Finder 双击同一应用包，再用新进程号采集。若未建立 CLI 链接，两个入口均把 `writer` 指向本次验收的应用包内 `Contents/MacOS/writer`。

```bash
python3 -B "$record" capture --writer "$writer" --pid "$pid" --entry finder "$out/finder.json"
```

脚本通过 [Apple 的 proc_pidpath](https://github.com/apple-oss-distributions/xnu/blob/main/libsyscall/wrappers/libproc/libproc.h) 取得进程路径，比对 CLI 所指的包内程序，检查本机代码签名、应用标识及包内声明的构建和源码版本。请使用原生终端与原生 Python，Rosetta 结果不能计入此轮。启动方式由测试者填写。仍需核对签名来源、界面显示的构建、系统输入法、中英文回退、Retina、触控板、分屏与跨屏。依照 [Mac 退出场景](macos.zh-CN.md)逐个验证关闭和恢复。

## 填写与复核

采集器不会读取正文、剪贴板、账号或密钥，也不会操纵睡眠、显示设置或输入法。保持 JSON 中的构建、后端、入口和采集时间不变。每项 `checks` 初始为 `pending`，实际操作后改为 `pass` 或 `fail`，用 `evidence` 填写观察到的结果和脱敏截图编号。例如“150% 副屏右下角选中第二候选，提交一次，取消第二次预编辑后重开正文不变，见图 04”。特别核对跨应用复制、选择文件、刚输入即关闭、唤醒后继续输入和离线退出。

```bash
python3 -B "$record" check "$out"/*.json
python3 -B tests/packaging/test_device_acceptance.py -v
```

第 2 版报告核对系统、架构、发布构建信息与实际程序摘要。采集器用系统启动标识、用户和输出目录生成本轮代号，再结合 PID 生成进程代号。报告不写入这些原始值。在同一进程切换缩放可以多次采集，但终端与 Finder 或启动器必须使用不同进程。脚本能识别把同一进程改填为两个入口的情况，无法判断一次独立启动究竟由谁发起，也无法防止人为篡改 JSON。旧版缺少这些字段，需单独保留。

同一组仅放一台设备、一个构建的原生记录。两种启动方式都要覆盖通用项目，Linux 的缩放项目按对应缩放记录核对。脚本拒绝混合构建、缺少第二种入口、把 XWayland 当原生 Wayland、缺缩放或多屏记录、漏填证据及失败项。它核对记录完整性，不能代替实机观察。若重测，请保留原始失败记录，并另建新一组结果。

本轮在 Ubuntu 上用合成报告复现并修正了同进程改填入口、混用设备、错误目标架构、缺失应用包核验及跨缩放失败项被忽略的问题。7 项脚本测试通过，签名和平台信息使用模拟输入，实机状态不变。
