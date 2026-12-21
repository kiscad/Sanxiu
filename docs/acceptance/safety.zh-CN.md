# 写入安全验收

## T02 · 一份本地文库一个写入进程

Linux x86_64，release SHA-256 `a2dc1f19892950f92b9c3073d1a05832c5a5c276a16d5604df476f74c0defe6f`。Linux 的本地目录锁在 SQLite 建库、迁移、修复或同步前生效，并在写队列退出后释放。进程内的短事务共享锁，另开窗口或写入命令必须独占。重复打开提供只读正文预览，可按左右键切换笔记，按回车重新尝试接管。旧版程序和直接改写数据库的外部工具不遵守此锁，请先关闭。各机必须使用各自的本地目录。

- `cargo test --locked -p writer-store` 通过 103 项。写入 CLI 与只读查询由 `cargo test --locked -p writer --test vault_lease` 覆盖，验证路径别名、锁早于建库、两库互不干扰、另一进程可以读取和导出、不能写入。
- `cargo test --locked -p writer --bin writer tests::vault` 通过 11 项。切入被占用目标失败后，旧窗口仍有写权限，目标内容不变。释放目标后可切换，离开后可重开原库。
- `python3 -B tests/desktop/vault_lease.py target/release/writer` 在专用 Xvfb 和 lavapipe 运行。两个真实 GUI 进程使用同一目录的不同别名。第二个窗口按 x 后内容仍为 `from Aba`。强制结束第一进程，第二窗口按回车接管，写入 y，正常退出再重开，写入 z 后为 `from Abayz`。两次正常退出码均为 0。该验证仅覆盖本机 Linux。
