# 写入安全验收

## T02 · 一份本地文库一个写入进程

Linux x86_64，release SHA-256 `a2dc1f19892950f92b9c3073d1a05832c5a5c276a16d5604df476f74c0defe6f`。Linux 的本地目录锁在 SQLite 建库、迁移、修复或同步前生效，并在写队列退出后释放。进程内的短事务共享锁，另开窗口或写入命令必须独占。重复打开提供只读正文预览，可按左右键切换笔记，按回车重新尝试接管。旧版程序和直接改写数据库的外部工具不遵守此锁，请先关闭。各机必须使用各自的本地目录。

- `cargo test --locked -p writer-store` 通过 103 项。写入 CLI 与只读查询由 `cargo test --locked -p writer --test vault_lease` 覆盖，验证路径别名、锁早于建库、两库互不干扰、另一进程可以读取和导出、不能写入。
- `cargo test --locked -p writer --bin writer tests::vault` 通过 11 项。切入被占用目标失败后，旧窗口仍有写权限，目标内容不变。释放目标后可切换，离开后可重开原库。
- `python3 -B tests/desktop/vault_lease.py target/release/writer` 在专用 Xvfb 和 lavapipe 运行。两个真实 GUI 进程使用同一目录的不同别名。第二个窗口按 x 后内容仍为 `from Aba`。强制结束第一进程，第二窗口按回车接管，写入 y，正常退出再重开，写入 z 后为 `from Abayz`。两次正常退出码均为 0。该验证仅覆盖本机 Linux。

## T03 · 旧操作不能应用到另一份正文

Linux x86_64，基于 `81d3202`。新事务必须从起始快照构造，记录笔记 ID、标记格式、正文和内嵌对象的摘要。写队列在同一 SQLite 写事务中检查摘要与修订号。撤销、重做也核对对应的结果内容。这个条件只用于当前编辑，不进入传输格式。旧日志可以按历史顺序读取，不能作为新意图重新提交。重复发送已提交的同一事务仍按原有机制返回回执。

- `cargo test --locked -p writer --bin writer replacement` 3 项通过。两句柄分别持有同编号的 `VWXYZ中文` 和 `ABCDE中文`。再次读取后提交旧操作、排队提交、反序列化旧日志提交都被拒。两端仍是 `ABCDE中文`，仓库未新增记录，新编辑可正常保存。另测分屏主副窗口在刷新后收到旧观察通知，均未改变已保存稿。
- `cargo test --locked -p writer-core --lib origin_tests` 通过。同号异文和仅脚注变化都会拒绝旧操作，失败后撤销、重做历史仍可用于正确原稿。
- 接入编辑起点后工作区原有 434 项测试通过，另有 2 项规模实验默认跳过。旧行为对照仍由 T01 的固定版本执行。

## T04 · 找回被拒绝的草稿

Linux x86_64，基于 `30d8778`。保存失败时先用「重试」。如检测到旧正文，点击「另存恢复副本」，在主目录生成私有的 `Sanxiu-Recovery-…` 恢复目录。校验成功后选择「切换到恢复副本」可以直接续写。恢复库位于该目录下单独的 `Recovered-…` 子目录。原文库、默认文库指针和同步绑定不随操作改变。恢复后只包含未提交稿和引用的附件，稿件放在收件箱，作为新历史的起点。要取回原文库全部历史，请使用整库备份。

也可用 `writer restore-drafts 恢复副本目录 尚不存在的目标目录` 重新生成独立文库。该命令不会打开当前文库。恢复副本校验失败时保留错误和当前编辑器。若保存期间继续编辑，应重新另存最新草稿。

- `cargo test --locked -p writer --bin writer rejected_same_revision` 通过。用第二个存储句柄将 `from Aba` 换为同修订的 `from Abc`，旧窗口输入 x 后仍显示 `from Abax`。重试和发布均被拒绝，独立恢复后可续写为 `from Abax续写`，源库和远端稿始终为 `from Abc`。
- `cargo test --locked -p writer --bin writer recovery::tests` 通过。删除源附件后恢复中文、嵌套脚注图片、批注、表格内图片与 Markdown 图片，三个附件全部核验。改动正文文件、缺少图片和已存在的目标均停止。
- `cargo test --locked -p writer --test recovery_cli` 5 项通过。`cargo test --locked -p writer-io --test m06_interchange` 2 项通过。
