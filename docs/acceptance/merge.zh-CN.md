# T27–T29 合并与冲突验收

测试使用 Ubuntu x86_64 的隔离文库、模拟 rclone 与 Xvfb，图形驱动为 lavapipe。此处验证冲突处理，真实网络与其他系统留给平台验收。

| 任务 | 修复前 | 回归结果 |
| --- | --- | --- |
| T27 | 已置顶两篇时冲突副本抢占第三个槽位并改变原稿位置，三篇时无法保留两份 | 2／3 篇置顶均能保留两份。比较原稿的槽位与手动顺序，恢复后检查副本的附件、版本和续写。另一设备接收合并结果，仓库只多一个版本 |
| T28 | 一端将收件箱改名，另一端编辑正文，即触发整库选择 | 改组名、增删标签、移动和组合整理均能保留另一端的正文、历史及附件。交换两端后得到相同快照。目标被删、重排、粘连、拆分或移动顺序冲突时保留人工选择 |
| T29 | 所有冲突沿用一个选择 | [逐篇选择](merge/mixed-back.png)后可以[核对数量](merge/mixed-pending.png)。取消不改动文库或仓库。实测一个冲突取本机、另一个取远端，确认后只发布一次，另一台接收相同正文。协议测试另覆盖三篇分别选本机、远端、两份，以及两端各自发生新改动后拒绝旧确认 |

执行构建的 SHA-256 为 `c9f6018cee4d8ce6749c1e4f52f1f112b8bf8f5db497a321fdd2b5a97d974e7e`。[多篇桌面报告](merge/desktop.json)记录 14 项检查、5 次正常退出和各张截图摘要。仓库中仅保留两张关键截图。单篇桌面脚本另通过 22 项检查。存储层通过 105 项测试，另有一项显式忽略的万篇压力测试。应用中同步相关的 25 项测试通过。

从工程根目录复跑以下命令。Xvfb 不在 PATH 时需另传 `--xvfb`，选择 lavapipe 可用 `--icd` 指定驱动清单。

```bash
export RUST_FONTCONFIG_DLOPEN=1
cargo test --locked -p writer-store
cargo test --locked -p writer --bin writer sync::
cargo build --release --locked -p writer
python3 -B tests/desktop/drive.py target/release/writer
python3 -B tests/desktop/sync_conflicts.py target/release/writer
```
