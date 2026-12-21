# 新机加入与自动交接验收

## T13　创建与加入

Ubuntu x86_64，Xvfb 与 lavapipe，桌面程序 SHA-256 为 `90744e46873c128c6dba6c121ea820d1aac0bb0b52484f3072d24815b3de9622`。独立临时文库和配置，内容为合成样稿。

- [rclone 桌面报告](handoff/enroll-drive.json)覆盖[空目录拒绝加入](handoff/drive-empty-join.png)、拒绝同名创建、[只接收预览](handoff/drive-b-review.png)、备份、接收、再发布、冲突与本机退出登录。脚本在核对预览后、点击确认前检查本地没有绑定文件。
- [SSH 桌面报告](handoff/enroll-ssh.json)覆盖创建前远端目录仍不存在、两份不同正文、接收附件、启动断网重试、退出前上传及关闭自动同步。使用只允许测试路径的 shell 与模拟的 rclone 命令，没有访问真实账号。
- 协议专项 31 项通过，1 项重型实验另跑。错误入口、伪造首次本机发布选择、取消、重新使用旧目标、确认前本地与远端变化均不能授权上传或替换。新机看见多个分支时要求先用已绑定设备处理。加入前后均核对版本，预览与确认会各读取一次完整远端快照。

复跑使用 `cargo test --locked -p writer --bin writer sync::protocol::tests` 和[合成桌面说明](../SYNC_REPOSITORY.zh-CN.md#复现实验)中的 `drive.py`、`ssh_sync.py`。真实账号、跨机器 SSH 和系统休眠另行验证。
