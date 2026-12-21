# 新机加入与自动交接验收

## T13　创建与加入

Ubuntu x86_64，Xvfb 与 lavapipe，桌面程序 SHA-256 为 `90744e46873c128c6dba6c121ea820d1aac0bb0b52484f3072d24815b3de9622`。独立临时文库和配置，内容为合成样稿。

- [rclone 桌面报告](handoff/enroll-drive.json)覆盖[空目录拒绝加入](handoff/drive-empty-join.png)、拒绝同名创建、[只接收预览](handoff/drive-b-review.png)、备份、接收、再发布、冲突与本机退出登录。脚本在核对预览后、点击确认前检查本地没有绑定文件。
- [SSH 桌面报告](handoff/enroll-ssh.json)覆盖创建前远端目录仍不存在、两份不同正文、接收附件、启动断网重试、退出前上传及关闭自动同步。使用只允许测试路径的 shell 与模拟的 rclone 命令，没有访问真实账号。
- 协议专项 31 项通过，1 项重型实验另跑。错误入口、伪造首次本机发布选择、取消、重新使用旧目标、确认前本地与远端变化均不能授权上传或替换。新机看见多个分支时要求先用已绑定设备处理。加入前后均核对版本，预览与确认会各读取一次完整远端快照。

复跑使用 `cargo test --locked -p writer --bin writer sync::protocol::tests` 和[合成桌面说明](../SYNC_REPOSITORY.zh-CN.md#复现实验)中的 `drive.py`、`ssh_sync.py`。真实账号、跨机器 SSH 和系统休眠另行验证。

## T14　交接状态与设备标识

Ubuntu 合成桌面 SHA-256 为 `59d9150e5b4035914c65c6342536820e102cc79c9af4fd5fc7ecc79ce0a65d85`。应用测试 142 项通过，2 项重型实验单独运行。相同构建在 SSH 和 rclone 合成桌面流程均通过。

- [接收后又写了一段](handoff/status-pending.png)时可同时看到本机待上传、上次确认的版本、时间和另一台设备的标识。[SSH 断网](handoff/status-offline.png)保留本地稿并标记离线。标题栏状态可以直接打开同步设置。
- 只核对已经落盘的逻辑内容，不把输入、工作区布局或旧任务返回的结果当作本次写作已发布的证据。关闭自动传输时，仍可在本机核对摘要。
- `optional_device_labels_survive_archiving_but_cannot_change_a_review` 检查旧版本、重复标识、档案校验和版本比较。来源标识可被有仓库写入权的人改动，仅供区分设备，不能证明真实身份。

## T15　保存后自动交接

[实测报告](handoff/after-save.json)使用桌面构建 `86ae6963bd51` 和两个独立配置。模拟 rclone 后端，真实键盘与计时器。两次输入相距约 3 秒，从最后一次保存到检测到发布约 5.95 秒，只有一个新版本。关闭自动交接后写入另一段，7 秒后和[重开后](handoff/pending-after-restart.png)远端都未变化，重新启用后自动补传。另一台接收后没有重复发布。SSH 合成桌面通过断网后恢复及定时同步关闭检查。

所有变更以写入后的文库逻辑摘要为准。编辑队列另有逐批回执，正文在最后一次回执后等待 5 秒。其他修改在后台核对本地摘要后计时。没有变化时沿用同一 SQLite 连接上的 `data_version` 缓存。正常自动交接每 15 分钟复查，临时网络错误每 30 秒重试，不读取操作系统网络配置。

复跑命令为 `python3 -B tests/desktop/sync_after_save.py target/release/writer`。应用测试 147 项通过，2 项独立重型实验另跑。

## T16、T18　退出、切库和两端交接

同一台 Ubuntu x86_64 上的两个独立用户目录，各有一份临时文库、设置和本机凭据。使用真实桌面进程、Xvfb、lavapipe、隔离的 SSH shell 与 rclone 命令替身。桌面程序 SHA-256 为 `f193f7f643f404505c68e68316c2450fa6f5c418dba082094c72d0f38d4f0443`。没有使用用户账号、网络或已有仓库。

| 验证 | SSH | rclone |
| --- | --- | --- |
| A 创建，写完即关，B 加入并立即写回，A 启动断网再恢复，丢失回执，离线退出，重开补传 | [通过](handoff/ssh_leave.json) | [通过](handoff/drive_leave.json) |
| 真实闲置 302 秒，不改系统时钟，移动鼠标后接收且没有重复发布 | [通过](handoff/ssh_resume.json) | [通过](handoff/resume.json) |

- [最后一次写入成功但回执丢失](handoff/ssh_leave-unconfirmed.png)时，重试前后均有 4 个版本。随后断网按 L 离开，本机保留 `firstxyzq`，重开补传后两边正文相同，远端共 5 个版本。SSH 全程不开 10 秒轮询。
- 同构建复跑 `ssh_sync.py`、`drive.py`、`sync_after_save.py`、`sync_branches.py` 和 `sync_conflicts.py`。覆盖 Esc 取消、关闭自动同步后重启、明确恢复传输、退出本机 Drive 登录、保留另一个配置、三端分歧和两篇不同选择。普通 SSH 由系统管理身份，没有应用账号退出步骤。
- GPUI 测试 `pending_handoff_may_cancel_or_switch_without_crossing_vaults` 使用已暂停的绑定。先取消，继续原稿，随后选择仅存本机切库。相同 ID 的两篇正文分别为 `XYAlpha` 和 `Bravo`。旧会话的延迟任务有单独的代际回归。等待编辑队列和子编辑器结束才允许离开。
- 按[复跑说明](../SYNC_REPOSITORY.zh-CN.md#复现实验)执行 [sync_leave.py](../../tests/desktop/sync_leave.py) 及 [sync_resume.py](../../tests/desktop/sync_resume.py)。后者默认依次跑两个后端，可用 `--case ssh_resume` 或 `--case resume` 分别运行。真正的主机休眠、凭据与 Tailscale 网络见 T22、T26、T32–T34。

## T17　接收时保护编辑现场

在新的数据库上重建两个编辑器和观察器。只按仍然存在的笔记 ID 恢复各自的选区、滚动位置、分屏比例和焦点。正文缩短时，选区两端收敛到完整字素或行内对象边界。原笔记移组时跟随原文，主笔记删除时优先显示尚存的副窗笔记。两个目标均消失时按新文库选择有效目标，空库不补演示稿。旧撤销记录不可用于新内容。

运行 `cargo test --locked -p writer --bin writer -- sync::reading replacement_detaches review_rejects_changes`。六项专项通过，同构建共 171 项应用测试通过，4 项外部命令和规模实验单独执行。

- 合成 GPUI 在两侧分别进入中文预编辑、表格、批注和脚注，检查子编辑器、尚未提交的事务以及备份任务均能阻止接收。使用真实本机写入队列。
- 已下载后再次本机编辑时，应用前的摘要复核拒绝替换。选择冲突处理方式后又编辑或远端发生变化，同样要求重新比较。
- 同一笔记的两个反向选区和独立滚动请求均能重建。新内容从 5 字节改为“界”后选区合法，旧编辑器通知及撤销不会写入新版本。滚动高度最终以新正文可显示范围为限。实机输入法候选窗与触控板仍需在平台验收。
