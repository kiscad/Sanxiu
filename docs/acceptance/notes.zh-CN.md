# 笔记链接、最近打开与 Markdown 迁移验收

仅使用临时测试文库、合成笔记和附件。Linux GPUI 测试使用 `RUST_FONTCONFIG_DLOPEN=1`。

## T41　笔记链接和反向链接

在更多操作中选择“插入笔记链接”，输入关键词，回车确认。可先选择一段单行纯文本作为标签。按 Ctrl 或 Cmd 点击正文链接，或从“笔记链接与反向链接”查看出链和反链。返回与前进沿用原有导航键。

- 链接按笔记 ID 和创建时间定位，标题只作显示。旧式 `writer-local://sheet/<id>` 继续按 ID 解析，不做同名匹配。保留相同 ID 和创建时间的文库副本视为同一目标。未把本机授权用的文库标识写到笔记或同步协议。
- 反向引用按需从同一 SQLite 读事务中的最新检查点解析。排除废纸篓、代码样例和旧版本，不依赖易过期的第二份索引。
- `cargo test --offline --locked -j 3 -p writer-store --test note_links` 检查改名、移动、来源或目标删除与恢复、离线包还原、不同文库同名及复用旧 ID 的场景。
- `cargo test --offline --locked -j 3 -p writer --bin writer note_links::tests` 通过 F10 菜单、搜索框、回车插入、Ctrl 点击正文链接、前进后退、反链导航、取消后普通快速打开进行验证。Mac 真实 Cmd 点击和物理设备间交接待验。

## T42　最近打开与继续写作

- 更多操作 → 最近打开。记录本机实际打开顺序，去重后保留 100 条，前进、返回或另开分支不会丢弃此前访问。按回车恢复上次选区和滚动位置，丢失或删除的目标自动过滤。“清除记录”清空访问列表和非当前笔记的导航位置。文库侧栏“近七天修改”独立按修改时间筛选。
- 记录随本机工作区写入，不进入同步包。相同笔记 ID 的两个文库不会交叉继承阅读位置。完整的本机数据库备份仍可包含工作区数据。
- `cargo test --offline --locked -j 3 -p writer --bin writer -- recent::tests recent_is_local_to_the_open_vault` 覆盖分支历史、删除、定位和清除，以及独立临时配置下切库、恢复选区和脱机包隔离。`cargo test --offline --locked -j 3 -p writer-store --test r3_store workspace_extras` 验证旧格式读取和布局写入失败隔离。
