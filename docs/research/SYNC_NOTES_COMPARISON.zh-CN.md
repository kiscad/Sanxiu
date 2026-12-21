# 散修同步调研附录 · 两台设备都离线改过笔记后怎么办

**对散修最有用的组合是 Joplin 的逐项同步记录、Obsidian 的冲突副本和版本恢复、LiveSync 对共同祖先和附件的保护、Remotely Save 的操作预览。** 可以先沿用 SSH 或 Google Drive，在已有快照上合并互不依赖的修改。把附件从每次传输中拆出来是另一项优化。两者都可以由客户端完成。

本附录核查于 2026-12-21。散修对应提交 `9aabb48`。外部产品依据官方帮助、项目维护者的规范、发布记录和源码，未对这四种产品做联网实测。文中单列预发布功能与开发分支行为。各产品的服务端内部实现只写公开资料能确认的部分。另见[主报告](SYNC_DECISION.zh-CN.md#products)中的思源快照设计与选型结论。

## 1. 同一个离线场景，四种处理办法

电脑 A 和 B 都拿到了周一的笔记。周二 A 在家改《提纲》，B 在路上改《取材》，两台电脑从未同时联网。周三 A 先同步、关机，B 再联网。**此时两篇都该保留。** 只有当两边改到同一份内容，或发生删除分组与编辑子笔记之类的关联操作时，才需要判断两份改动能否并存。

| 方案 | 哪些内容可以独立到达另一台电脑 | 双方又改了同一篇时 | 设备错开上线的条件 |
| --- | --- | --- | --- |
| 散修 v1 | 每次发布完整文库，连《提纲》和《取材》也会一起进入版本选择 | 用户选择一份整库内容，另一边要从原副本或历史找回 | 现有 [SSH 或 Drive 快照](../VAULT_SYNC.zh-CN.md) |
| Joplin | 笔记、笔记本、标签、资源等分别跟踪 | [保留冲突笔记](https://joplinapp.org/help/apps/conflict/)，另有[预发布的三方合并](https://github.com/laurent22/joplin/releases/tag/v3.8.4) | [Joplin Server、WebDAV 等持久化目标](https://joplinapp.org/help/dev/spec/sync/) |
| Obsidian Sync | [按文件跟踪](https://obsidian.md/help/sync/vault-types)，离线修改排队 | Markdown 可[自动合并或另存冲突副本](https://obsidian.md/help/sync/troubleshoot) | 官方托管远端库 |
| Self-hosted LiveSync | 文件修订记录引用可重用的数据块 | [比较分支的共同祖先](https://github.com/vrtmrz/obsidian-livesync/blob/1.0.57/docs/specs_conflict_resolution.md)，有歧义时保留分支 | [CouchDB 或对象存储](https://github.com/vrtmrz/obsidian-livesync/blob/1.0.57/README.md)能中转，纯 P2P 要求同时在线 |
| Remotely Save | [按路径比较文件](https://github.com/remotely-save/remotely-save/blob/0.5.25/pro/src/sync.ts#L730-L760)，按计划上传、下载或删除 | [基础版选较新或较大，Pro 可合并小型 Markdown](https://github.com/remotely-save/remotely-save/blob/0.5.25/pro/README.md) | [WebDAV、S3 兼容存储等](https://github.com/remotely-save/remotely-save/blob/0.5.25/README.md) |

这里有三种不同的粒度。**判断冲突**可以按笔记和关联关系，**网络传输**可以按附件或一组改动，**本机提交**仍可把拆分笔记、迁移图片引用和重排放进同一个事务。先改变其中一项，无需同时重写另外两项。

## 2. Joplin 最接近散修的数据模型

### 同步记录与服务器能力分开

Joplin 先把数据保存在本机。客户端通常尽快上传修改，定期拉取其他设备的更新。按[同步规范](https://joplinapp.org/help/dev/spec/sync/)，客户端在 `sync_items` 中按目标跟踪条目，记录同步时间、无法同步的状态等。同步器决定哪些条目需要处理，存储驱动提供读写、列举、删除等能力。即使远端使用文件，[同步目录也属于应用的内部格式](https://joplinapp.org/help/faq/#is-it-possible-to-use-real-file-and-folder-names-in-the-sync-target)，不能当成可随意编辑的 Markdown 导出目录。

两种后端都支持增量传输，但找出变动的方法不同。

- **Joplin Server** 的[增量接口](https://joplinapp.org/help/dev/spec/server_delta_sync/)返回创建、修改和删除事件及下一页游标。服务端可合并同页的重复更新，客户端仍可能收到重复删除。已经删除的对象再次收到相同删除，应当直接跳过。收到 `resyncRequired` 时要丢弃游标，重新核对完整数据。事件流不能充当逐次编辑历史。
- **WebDAV** 在所查开发分支中由[驱动](https://raw.githubusercontent.com/laurent22/joplin/dev/packages/lib/file-api-driver-webdav.js)列目录并调用 `basicDelta`，通过已同步 ID 与当前列表的差异推断删除。这一路径启用[删除保护](https://github.com/laurent22/joplin/blob/dev/packages/lib/file-api.ts#L570-L596)时，待删比例达到 90% 就会中止。这个比例不能推广到所有后端。官方[迁移提示](https://joplinapp.org/help/faq/#all-my-notes-got-deleted-after-changing-the-webdav-url)也警告，错误切换到空目录可能被解释为大量删除。

Joplin 可以直接使用现成的 [WebDAV 服务](https://joplinapp.org/help/apps/sync/webdav/)。自建专用服务要另外维护服务进程和数据库。[Joplin Server 部署说明](https://github.com/laurent22/joplin/blob/dev/packages/server/README.md)提供 Docker 测试方式，生产部署说明使用 PostgreSQL。散修目前的[远端接口](../../apps/writer/src/sync/protocol.rs#L152)只要求列举、上传和下载。可以先给客户端增加逐项基线，等目录扫描实测成为瓶颈，再判断专用服务的游标是否值得这些维护成本。

### 同篇冲突有明确的版本边界

[用户帮助](https://joplinapp.org/help/apps/conflict/)给出的基本处理方式是把本机版本保存在冲突笔记本里，再把远端版本放到原笔记。附件也可能发生冲突。[同步器的冲突处理代码](https://github.com/laurent22/joplin/blob/dev/packages/lib/services/synchronizer/utils/handleConflictAction.ts)为资源单独生成冲突记录，并在远端资源仍存在时安排重新下载。

[桌面 v3.8.4 预发布说明](https://github.com/laurent22/joplin/releases/tag/v3.8.4)列出了自动合并不重叠修改的功能。以下是[自动合并规范](https://joplinapp.org/help/dev/spec/conflict_auto_merge/)描述的行为，不能假定每个稳定版都已默认开启。

1. 后同步的客户端用上次双方确认的标题和正文、本机内容、远端内容做三方比较。基线按同步目标保存。单有摘要只能判断是否相同，无法还原哪几行发生了变化。
2. 按行处理。只有一边修改或两边改成相同内容时可以接受。两边在同一行或相邻行做了不同修改时可能冲突。若只有局部冲突，两份笔记都可以先纳入无冲突的改动，缩小人工比对范围。
3. 缺基线、无法解密、只读或锁定、重复行导致定位不明、差异计算超出限制等情况，退回冲突副本。规范特别说明其放弃了容易悄悄重复文字的词级合并。

**散修值得先借鉴第 1 和第 3 点。** 先保证有足够证据区分“没改”和“改了”，并保全两份原稿。即使正文行互不相邻，散修的表格、脚注、批注和图片位置也可能一起变动。只给 Markdown 打补丁会遗漏这些信息。

### 删除、附件与历史各有生命周期

- 删除笔记先进入[废纸篓](https://joplinapp.org/help/apps/trash/)。恢复时原笔记本已不存在，笔记可放至根级。这个回退策略适合改成散修的“恢复到收件箱”，同时告诉用户原位置。
- [附件通过 ID 引用](https://joplinapp.org/help/apps/attachments/)，默认全部下载以便离线使用，也可按打开笔记或点击附件再下载。失去引用的资源按笔记历史设置清理。对散修，先复用已传输的文件就能节约带宽，仍可保持两端完整离线可读。
- [笔记历史](https://joplinapp.org/help/apps/note_history/)会跨设备同步。修改期间通常每十分钟记录一版，默认保留 90 天。恢复会生成副本。某台机器缩短保留期，清理结果也会同步，实际上最短设置会影响全部设备。[历史实现](https://joplinapp.org/help/dev/spec/history/)存储差异，节省空间的代价是还原旧版要逐步重建。
- [端到端加密](https://joplinapp.org/help/apps/sync/e2ee/)由一台设备先启用，其余设备依次同步并解锁。按[加密规范](https://joplinapp.org/help/dev/spec/e2ee/)，条目在发送前序列化时加密，客户端在后台解密。新设备收到密文和用户已经可以离线阅读，是两个应分别显示的状态。

## 3. Obsidian Sync 最值得借鉴的是用户如何看见并修复分歧

每台设备都有本地文件。应用重新联网且运行时，把离线修改发往官方远端库，其他设备收取变化。[本地与远端库](https://obsidian.md/help/sync/vault-types)说明按文件跟踪与传输。官方 [Headless Sync](https://obsidian.md/help/sync/headless) 可以在自己的机器上持续运行，但它仍是连接官方服务的客户端，需要订阅。后面两种插件各自有自己的协议和存储。

**同一文件如何处理取决于类型。** [官方冲突说明](https://obsidian.md/help/sync/troubleshoot)写明 Markdown 默认使用 diff-match-patch，可能产生重复段落或格式问题。自 1.9.7 起，可在各设备选择冲突文件模式，原路径保留远端版本，本机改动另存为带设备名和时间的副本。Canvas 等其他文件按最后修改时间取胜，设置 JSON 则另有键合并规则。公开文档没有在此承诺任意“整篇删除与另一端改写”都能无损自动处理。

**把恢复做成用户能直接找到的操作。** [版本历史](https://obsidian.md/help/sync/version-history)支持查阅笔记、附件和已删除或改名的文件。官方列出的笔记保留期是 Standard 一个月、Plus 十二个月，附件旧版为两周。恢复普通旧版会替换当前内容。若散修采用“先恢复为副本”，可以沿用[现有备份恢复接口](../../crates/writer-store/src/backup.rs#L237)的交互思路，减少第二次误覆盖。

**排除同步、暂未下载、已删除需要三个状态。** [选择性同步说明](https://obsidian.md/help/sync/settings)指出，后来排除的文件可能仍留在远端。反过来，[官方常见问题](https://obsidian.md/help/sync/faq)警告，另一套网盘把文件改成仅在线可用，可能被当作本机删除并传播。散修只有在明确记录删除意图时才应生成删除操作。

新远端库默认启用[端到端加密](https://obsidian.md/help/sync/security)，也可选服务方持钥。它不加密本地库，部分设备、时间和映射元数据仍可被服务端看到。散修若引入这项能力，也应说明服务器能看到什么、丢失口令后如何从仍能读取的本机副本重新建库，以及旧明文快照如何处置。

## 4. Self-hosted LiveSync 展示了增量同步的正常路径和失败路径

这个社区插件的 [1.0.57 说明](https://github.com/vrtmrz/obsidian-livesync/blob/1.0.57/README.md)区分了三种连接。CouchDB 支持持续同步，自托管时还要维护服务和备份，移动端须配置[有效的 HTTPS 连接](https://github.com/vrtmrz/obsidian-livesync/blob/main/docs/setup_own_server.md)。S3 兼容存储可按保存或定期交换压缩的变更日志。纯 WebRTC 需要两台设备同时在线，还要有信令中继。长期错开使用两台电脑，持久化中转更合适。

本地仍是普通文件。插件将文件切块，修订元数据记录路径和块的顺序，未改变的块可以复用。它支持[端到端加密](https://github.com/vrtmrz/obsidian-livesync/blob/1.0.57/docs/settings.md)，[对象存储配置说明](https://github.com/vrtmrz/obsidian-livesync/blob/main/docs/setup_object_storage.md)提醒，加入设备用的加密配置链接中包含存储凭据，链接和口令应分别保管。

### 冲突不能只看数据库选中了哪个版本

[1.0.57 冲突规范](https://github.com/vrtmrz/obsidian-livesync/blob/1.0.57/docs/specs_conflict_resolution.md)给出了几项可验证的处理规则。

- PouchDB 能确定一个默认显示版本。用户可能仍在编辑另一条分支，因此设备要记住上次实际写入本机文件的修订。编辑、删除和改名都要能追溯到这份内容。
- 文件名匹配，且能读到双方共同祖先时，才尝试保守地合并互不重叠的文本或结构化改动。历史已压缩、祖先不可读或分支缺块时，不能猜测基线或自动删掉不可读版本。
- 冲突期间删除文件，会在用户看到的分支上写入逻辑删除，另一条分支仍可供选择。跨路径改名先存新文件再记录旧路径删除。两步之间中断时，用户仍能核对两份副本。
- 对话框打开期间分支又变了，先前的选择失效。规范也披露了一个例外，现有兼容实现处理不同二进制文件时，仍可能按修改时间选择。散修应保留双方引用过的附件，让用户决定采用哪个。

### 三个适合加入测试的实际故障

| 维护者披露的情况 | 散修可以怎样验证 |
| --- | --- |
| [1.0.56](https://github.com/vrtmrz/obsidian-livesync/releases/tag/1.0.56) 修复上传在批次中途停止、重试跳过余下项的问题 | 上传附件后、发布提交前断线。重启后补齐剩余内容。接收端不能看见指向缺失文件的已完成版本 |
| [同一版本](https://github.com/vrtmrz/obsidian-livesync/releases/tag/1.0.56) 处理较新的上传先抵达、早先的变动被漏收的问题，仍提供重新扫描入口 | 让较旧批次迟到、跨分页并打乱时间。按提交标识去重并核实缺口，能在保留未上传修改的前提下重新扫描 |
| [1.0.57](https://github.com/vrtmrz/obsidian-livesync/releases/tag/1.0.57) 增加启动时大量文件缺失的确认，还允许在解决冲突前另存修订副本 | 模拟挂载未就绪、账号换错、列表只返回第一页。停止破坏性操作，说明哪些内容不可见，给出重试和导出入口 |

[CouchDB 的回收规范](https://github.com/vrtmrz/obsidian-livesync/blob/main/docs/specs_garbage_collection.md)还揭示了一个代价。该测试性维护功能保护当前文件、未解决分支及必要的共同祖先，普通旧版独占的数据块仍可能被回收。修订号还在，正文却可能已无法重建。散修若承诺某个命名版本或备份可恢复，必须额外保留它引用的全部附件，直到承诺的保留期结束。

## 5. Remotely Save 的预演和空目录保护容易移植

[0.5.25 的使用说明](https://github.com/remotely-save/remotely-save/blob/0.5.25/README.md)支持自建 WebDAV、MinIO 等，手动或定时同步，也能按路径和大小跳过文件。指定密码后才启用端到端加密。共享一个桶时应为不同文库使用独立前缀，保护含凭据的配置文件。大附件若被跳过，另一个设备可能只有引用。

它的[同步器](https://github.com/remotely-save/remotely-save/blob/0.5.25/pro/src/sync.ts#L1895-L1994)将远端列表、本地列表和上一次同步记录按路径组合，先生成并保存计划，预演模式跳过实际文件写入和删除。历史计划记录的是判断与动作，不能据此承诺可还原任意旧版正文或附件。项目也明确要求先备份。

- [普通双向同步的判定](https://github.com/remotely-save/remotely-save/blob/0.5.25/pro/src/sync.ts#L974-L1128)中，某文件一端消失，另一端仍与上次记录相符时可传播删除。若另一端判定为已修改且未超大小限制，可能把修改版复制回来。删除与修改的意图没有同时保留。对散修，建议展示“移入废纸篓”和“保留修改版”两项事实，让用户决定。
- [比较逻辑](https://github.com/remotely-save/remotely-save/blob/0.5.25/pro/src/sync.ts#L732-L759)使用修改时间和大小等元数据。[基础版与 Pro 的差别](https://github.com/remotely-save/remotely-save/blob/0.5.25/pro/README.md)在于前者可保留较新或较大的文件，后者另可合并小型 Markdown、复制大型 Markdown 或其他类型文件。删掉冗文是常见写作行为，体积更大无法代表作者意图。
- [一端完全为空的特殊处理](https://github.com/remotely-save/remotely-save/blob/0.5.25/pro/src/sync.ts#L399-L414)会忽略上次列表，避免推导出整库删除。另有[批量改删上限](https://github.com/remotely-save/remotely-save/blob/0.5.25/pro/src/sync.ts#L1704-L1729)，[默认配置](https://github.com/remotely-save/remotely-save/blob/0.5.25/src/main.ts#L144-L149)为 50%。散修应继续在已绑定目标的共同版本消失时停止，再辅以数量、比例和影响范围预览。即使只损失一篇重要笔记，目标身份异常也值得拦截。

## 6. 落到散修，先验证三件事

**第一，承诺能恢复的每一版，都必须能打开其中的图片。** 散修已有[按内容摘要存放附件](../../crates/writer-store/src/assets.rs#L59)的基础，但[本仓库的附件复现](SYNC_MODEL_AUDIT.zh-CN.md)显示，拆分笔记或删除命名版本仍引用的图片后，整包校验可能成功而恢复后图片缺失。先核对原稿中的内部链接、内嵌对象、废纸篓、历史和冲突分支，再讨论跨版本重用和清理。验收应在另一份空文库真正打开并校验图片。

**第二，让两篇独立修改都能保留。** [现有并发测试](../../apps/writer/src/sync/protocol/tests.rs#L134)中，A 新建 `alpha`，B 新建 `beta`。解决分叉后的新包确实引用两个父版本，但内容摘要等于用户选中的一方。可新增一条测试，同样的起点，要求 A、B 和后来加入的 C 都能看到两篇。先从[现有历史图](../../apps/writer/src/sync/protocol.rs#L238)中查找并验证共同快照，在临时库比较本机、共同版和远端。在缺少可靠祖先、同篇双改或跨篇约束不能满足时保全双方。确认前继续[复核本机和远端版本](../../apps/writer/src/sync/protocol.rs#L381)，应用时继续[事务内校验和备份](../../crates/writer-store/src/drive.rs#L287)。

实现时有两个边界。`note_documents` 是[可重建的只读 Markdown 视图](../../crates/writer-store/src/documents.rs#L1)，改标签也不会推进正文修订号。逐项比较应覆盖原稿、对象、归属与关系。另一个边界是[启动时会尝试清理 30 天前的废纸篓](../../apps/writer/src/main.rs#L300)，[清理会删除废纸篓记录和笔记行](../../crates/writer-store/src/writer_queue.rs#L580)。未来若传输单项变更，应单独记录删除及其父版本。让第三台设备离线超过清理期再带着旧稿返回，验证未改旧稿不会复活，离线新改动仍可找回。

**第三，测量只改一个字时到底传了什么。** [合成文库实测](SYNC_MEASUREMENTS.zh-CN.md)中，一份一直未变的 64 MiB 附件随 7 次修改重复入包。可先按整个附件复用，核实远端对象存在且完整，最后发布引用它的提交。接收方先收齐并校验依赖，再切换本地版本。以重复上传的附件字节数、请求数、接收耗时、备份增长和断网恢复结果决定是否继续分块。对两台错开使用的电脑，这一步比部署常驻协作服务更直接。

以上是设计建议。当前用户仍应遵循[现有交接和备份流程](../VAULT_SYNC.zh-CN.md)，尤其避免别的文件同步工具同时改写运行中的 SQLite 和 WAL。当前 SSH 保护传输，远端包未做端到端加密。若远端管理员也不应读取笔记，须在上传前解决正文、附件、历史与元数据的加密及新设备恢复问题。
