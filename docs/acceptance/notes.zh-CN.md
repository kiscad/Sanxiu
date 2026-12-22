# 笔记链接、最近打开与 Markdown 迁移验收

仅使用临时测试文库、合成笔记和附件。Linux GPUI 测试使用 `RUST_FONTCONFIG_DLOPEN=1`。

## T41　笔记链接和反向链接

在更多操作中选择“插入笔记链接”，输入关键词，回车确认。可先选择一段单行纯文本作为标签。按 Ctrl 或 Cmd 点击正文链接，或从“笔记链接与反向链接”查看出链和反链。返回与前进沿用原有导航键。

- 链接按笔记 ID 和创建时间定位，标题只作显示。旧式 `writer-local://sheet/<id>` 继续按 ID 解析，不做同名匹配。保留相同 ID 和创建时间的文库副本视为同一目标。未把本机授权用的文库标识写到笔记或同步协议。
- 反向引用按需从同一 SQLite 读事务中的最新检查点解析。排除废纸篓、代码样例和旧版本，不依赖易过期的第二份索引。
- 在同一草稿恢复包中，已保存过的笔记保留原 ID 和创建时间，恢复后可以互相引用或指向自身。旧包或未保存过的草稿若缺少创建时间，恢复时会提示部分链接可能失效。程序不会根据标题或其他笔记中的地址猜测原创建时间。
- `cargo test --offline --locked -j 3 -p writer-store --test note_links` 检查改名、移动、来源或目标删除与恢复、离线包还原、不同文库同名及复用旧 ID 的场景。
- `cargo test --offline --locked -j 3 -p writer --bin writer note_links::tests` 通过 F10 菜单、搜索框、回车插入、Ctrl 点击正文链接、前进后退、反链导航、取消后普通快速打开进行验证。Mac 真实 Cmd 点击和物理设备间交接待验。

## T42　最近打开与继续写作

- 更多操作 → 最近打开。记录本机实际打开顺序，去重后保留 100 条，前进、返回或另开分支不会丢弃此前访问。按回车恢复上次选区和滚动位置，丢失或删除的目标自动过滤。“清除记录”清空访问列表和非当前笔记的导航位置。文库侧栏“近七天修改”独立按修改时间筛选。
- 记录随本机工作区写入，不进入同步包。相同笔记 ID 的两个文库不会交叉继承阅读位置。完整的本机数据库备份仍可包含工作区数据。
- `cargo test --offline --locked -j 3 -p writer --bin writer -- recent::tests recent_is_local_to_the_open_vault` 覆盖分支历史、删除、定位和清除，以及独立临时配置下切库、恢复选区和脱机包隔离。`cargo test --offline --locked -j 3 -p writer-store --test r3_store workspace_extras` 验证旧格式读取和布局写入失败隔离。

## T43　全库 Markdown 迁移

通过更多操作 → 全库 Markdown 迁移，选择普通导入目录，或指定文库外未占用的新导出目录。先查看文件列表、跳过数量、失败和转换原因，确认后才写入。预览可关闭。命令行与界面使用同一套预览和执行逻辑，默认输出 JSON 预览，只有 `--apply` 执行写入。

```sh
writer export-markdown VAULT NEW_DIR [--apply]
writer import-markdown VAULT SOURCE_DIR [--copies] [--apply]
```

- 导出包含未删除的笔记、项目下的笔记及其目录。对重名、大小写和非法文件名分配安全名称，正文标题不改。保留原始纯文本，结构化对象通过修订导出转换，未嵌入的附件追加为链接。隐藏报告 `.sanxiu-report.json` 记录目录原名、附件列表和转换项。目标路径已存在或发布时被抢占则停止。
- 导入支持 UTF-8 的 `.md` 和 `.markdown`，按正文中的行内 Markdown 链接解析相对路径，处理循环链接、图片和普通附件。代码示例不参与转换。只导入目录内实际引用的普通附件。跳过隐藏项和符号链接，绝对路径和网络链接仅保留文字，引用目录外的相对文件或无效附件会阻止整批提交。单篇上限 16 MiB，合计正文 256 MiB，单附件 128 MiB，目录条目 10 万个。
- 用波浪号或反引号围栏、四空格缩进和行内代码测试相对链接。即使同名文件存在，样例也保持原文。独立绑定的附件按所属笔记追加链接，排除仅被历史或废纸篓保留的附件。同一份内容同时用作图片和普通文件时，文库只保存一份字节，导出目录按每个链接的扩展名分别生成文件。
- 默认根据相对路径、原始正文和直接引用的附件内容判重。重复导入不会覆盖本地改写。内容变化会导入新笔记，已跳过的旧笔记不重写链接。原件位于废纸篓时需恢复或选择副本。`--copies` 始终新建一组副本，并在这组副本内解析链接。附件在预览和写入时各核验一次，目录、笔记和附件绑定一并提交。失败后未绑定的暂存附件可由附件中心清理。
- Markdown 迁移不保留历史、废纸篓、草稿、项目设置、标签、置顶、阅读位置及结构化对象的编辑能力。链接锚点或查询参数在转换时省略并报告。引用式链接、Wiki 链接和 HTML 嵌入不自动转换。备份恢复或原样交接应使用原生备份和离线包。

合成测试均在 Linux 临时目录运行，实体 macOS/Omarchy 文件选择器和跨文件系统迁移待验。

- `cargo test --offline --locked -j 3 -p writer-store --test markdown` 验证事务故障回滚、跳过目标被删除和路径替换。
- `cargo test --offline --locked -j 3 -p writer-io --lib exchange::markdown` 验证大小写、中文、转义和目录边界。
- `cargo test --offline --locked -j 3 -p writer --test cli markdown_batch` 在隔离用户目录验证预览无写入，执行、跳过、副本与导出都指定显式路径。
- `cargo test --offline --locked -j 3 -p writer --bin writer -- markdown::tests note_links::tests recent::tests attachments::tests language_contrast_and_keyboard_navigation` 共 14 项通过。包括界面预览、取消、确认、再导入和副本。四篇笔记、两级目录、同名及大小写冲突、跨目录双向链接和附件导出后回导空库，核对标题、正文、层级和附件字节。另验证预览后附件被替换、非法编码、越界访问、目录被抢占。

## T44、T45　快捷键和命令面板

偏好设置 → 快捷键，可搜索、录入、恢复默认、导入和导出本机配置。更多操作 → 命令面板，默认 Ctrl+Shift+P，Mac 使用对应主修饰键。旧配置已占用时保留原绑定。面板支持中英文名称与关键词、方向键和翻页、回车执行及 Esc 返回。命令显示当前按键和不可用原因。全库 Markdown 迁移也使用同一命令表。

用 `cargo test --locked -p writer --bin writer shortcuts::tests` 和 `cargo test --locked -p writer-core shortcuts` 覆盖录入冲突、重置、文件选择往返、旧绑定、无结果、焦点、中文预编辑、子编辑器、导出与系统保留键。Linux 与模拟 Mac 的 GPUI 测试通过。实际窗口管理器拦截和系统修饰键留到 T22、T25、T26 确认。

[Wayland 脚本](../../tests/desktop/wayland.sh)还会在隔离桌面上用键盘打开快捷键设置，尝试把“快速打开”绑定到保存键，确认没有创建配置文件，再改成 Ctrl+J。脚本核对配置内容及 0600 权限，在拼音组词、脚注和表格编辑期间尝试相同按键，逐步检查正文、版本、脚注和表格。重开后验证 Ctrl+J，按退格重置单项，再用 Ctrl+O 搜索。2026-12-22，Ubuntu 嵌套 Sway 1.10.1、Fcitx5 和软件 Vulkan 上的候选 `bdd05ea` 通过 50 次文库核对和 12 处候选窗定位。实机仍需按[设备清单](device-trials.zh-CN.md)核对桌面快捷键占用及 Mac 修饰键。
