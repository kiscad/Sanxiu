# 散修文件文库 v1 草案

2026 年 12 月 24 日 · B01.04–09 · [实现入口](../../crates/writer-store/src/file_library/mod.rs) · [独立核验器](../../tools/read_file_library.py) · [可重做的演示](demo.zh-CN.md)

**B02 只产生第 1 代。** 编辑器仍然使用原来的 SQLite 文库。下文将首代已经落盘的字段与 B03 起要实现的在线提交协议分开说明。所有路径相对文库根。原稿、历史、附件及本机资料均按私密文件对待。

## 识别目录和读取一代

1. 先辨别用途。备份用旧备份清单和资源池标记识别，离线仓库按协议文件名、归档封条识别，单篇包入口为 `PACK.json`。这些输入使用专属命令。`.sanxiu-b02-*` 是未发布的工作区，崩溃后也不能把其中的库当成已发布结果。混合标记、文件类型不符或同名大小写冲突应停下核查。
2. 旧工作库有普通文件 `library.sqlite`，可伴有同一时点的 WAL。旧工作库与备份的判定、兼容矩阵和拒绝条件见[快照](snapshot.zh-CN.md)及[旧档案](legacy.zh-CN.md)。B 文库特意保留同名**空目录**，阻止旧应用新建同名数据库。不要删除这个目录。旧客户端拒开已做回归。
3. B 文库从 `FORMAT` 确认 `kind=sanxiu-library`、`format=1`、非零 UUID `library_id`、最低读写版本 `min_reader`、`min_writer` 和必需能力列表 `required`。首代两种最低版本均为 1，列表为空。只读端可以读取更高的最低写入版本。版本过高、必需能力未知、对象未知或清单结构无法解释时拒绝相应操作，保留原件。可另行检查已知格式的散落原稿。不得忽略未知字段后重新保存。
4. 从唯一入口 `CURRENT` 取得 `format, library_id, sequence, root`。沿 `root` 引用检查根清单，要求三处文库 ID 相同，入口与根的正整数序号一致。根含 `format, library_id, sequence, parts, logical_sha256, local, report`。只沿引用取文件。缺入口、校验失败及明显中断时停止正常打开。不得靠时间、最高修订或扫描选择当前稿。第一代没有 `PREVIOUS`。
5. 第一代导出只接受已存在父目录下未使用的名称，连空目录也拒绝。已存在的标记、旧库、仓库和资料包位置不作新库根。实际路径应互不嵌套，拒绝链接文件、多重硬链接、绝对路径引用、`..`、危险文件类型和越界。仅从受信任的本机私有父目录操作。迁出目录权限上限 0700，持久普通文件 0600。没有内建加密。

所有文件引用都是 `{path, byte_len, sha256}`。长度指实际字节数。摘要均用小写 64 位十六进制 SHA-256。路径必须能从类型和摘要精确推导。任何外来 ID、标题、原始文件名或 URL 都不得直接作为路径。令 `xx` 为笔记 ID 原始 UTF-8 字节的 SHA-256 前两位，`hh` 为目标文件字节摘要。

| 位置 | 内容和唯一来源 |
|---|---|
| `manifests/hh.json` | 根与不可变分片。根中 `parts` 必有 directory、relations、media、history。非空笔记桶各有一个 notes-xx，至多 256 个 |
| `notes/xx/hh.note.json` | 包含废纸篓在内的每一篇现稿。必须由对应分片唯一指向 |
| `history/xx/hh.note.json` | 命名版本的完整原稿，按所属笔记分桶。两个不同版本标识可复用同一份历史文件 |
| `assets/前两位/hh` | 附件字节，目录取附件摘要前两位。一个内容只保留一份，所有权由 media 及原稿绑定共同限定 |
| `local/state.json` | 根的 local 引用。新实例、工作区、资源文件清单、待核查事项和剪藏统计。固定路径限 B02 的一次性快照 |
| `local/migration.json` | 根的 report 引用。源证据、计数、历史归档目录和核验摘要。不能用于回放历史 |
| `capture-v1/catalog.sqlite` 与 `capture-v1/blobs/` | 可选的独立本机资料原件。剪藏身份、版本、旧引文、划线、配图和课题关联另行验证。不可作为缓存删除 |

## 原稿与身份

字段默认必填。清单和原稿都是 UTF-8 JSON，不带 BOM，禁止重复键、非法 Unicode、非整数数字。单个 JSON 文件最多 64 MiB，附件单独流式校验。数值采用有符号 64 位整数范围，修订、长度和偏移非负，时间沿用旧端 Unix 秒。类型不得相互替代。未知附加字段原样保留在文件中并参与摘要，当前读取器不执行它们。单篇打包逐字节复制原稿。旧格式对象解析后无法原样表达全部字段时阻止迁出。

| 原稿字段 | 约束 |
|---|---|
| `format, kind, required, markup` | 依次为 1、sanxiu-note、空数组、xl-v1 |
| `id, created_at, revision` | 非空笔记 ID、原创建时间、正文修订号。与当前分片或版本条目及所属笔记核对。标题与路径都不作身份 |
| `source` | 精确的编辑原文字符串。解码后保留换行、尾部空格、转义、组合字符、私密标记，不做 Unicode 归一化 |
| `objects` | 有序数组。元素为 `{id,start,end,kind}`。同一对象数组内 ID 非空且唯一。不同历史、不同子文档各自有作用域。不得按位置重新排序或消除重叠 |
| `links` | 按旧解析器访问顺序去重的内部链接列表。保留 `writer-local://sheet/ID?created=秒数`，允许原先无创建时间的旧链接。断链仍保留，不能按标题改指。外部 URL 留在原文和对象内 |
| `bound, unbound` | 两个互斥的完整附件摘要数组。前者含该稿有效绑定，后者是无权访问的字面地址。同目录有同摘要文件也不改变含义。历史仅按该版本实际引用和原有归属核查 |
| `content_sha256` | 去掉本字段后对整份原稿的规范 JSON 计算的摘要。包括身份、修订、链接及绑定。文件引用再对含本字段的实际文件计算一次 |

`start` 和 `end` 是所属 `source` 的 UTF-8 字节区间，包含起点、不含终点。必须落在字符边界且起点不大于终点。子文档坐标从零重新开始，顶层深度 0，最多嵌套到 16。每个 `kind` 只有一个区分类型的键。

| 类型 | 该键对应的对象 |
|---|---|
| Footnote | body 为含 source 与 objects 的子文档 |
| Annotation | note 为同样的子文档，可能含私密信息 |
| Image | asset 为绑定摘要或 null，caption 为字符串 |
| Video | url 和 caption 为字符串 |
| Link | target_heading、url 均为可取 null 的字符串，fallback_label 为字符串 |
| Equation | latex 为字符串，is_block 为布尔值 |
| Table | caption 为字符串，rows 为非空等宽二维数组。每格有字符串 text 和布尔值 is_placeholder，原稿保留占位文字，生成成稿时不输出占位示例 |

一个可手算的例子是 `"山e\u0301\r\n(tbl)\n〔注〕"`。山占 3 字节，e 占 1，组合重音占 2，回车换行占 2。表格锚点是 [8,13)，换行后批注为 [14,23)。批注内“私密注解”的第一个字为内部 [0,3)。孤立的 `(tbl)` 不自动生成表格。见[手写样本和七类对象测试](../../tests/file_library/test_reader.py)及[含脚注套批注的迁出测试](../../crates/writer-store/tests/file_library.rs)。

### 三种摘要与提交身份

- **编辑前摘要**沿用 [content_id](../../crates/writer-core/src/model.rs)。依次输入 ASCII 字节 sanxiu/edit-base/v1、ID、标记版本、原文、现行编辑模型顺序的紧凑对象 JSON。中间三个字符串前各加 8 字节小端长度。单独核对 ID、创建时间及修订。两端同号异文可区分，撤销到相同正文也递增修订。B02 原稿不重复存编辑请求或编辑前摘要。
- **文件摘要**检查落盘字节，变动一个空格也要重新计算。**逻辑摘要**递归按 Unicode 键顺序排序、紧凑编码 UTF-8，非 ASCII 保留，数组保序，字符串按 JSON 规则转义。逐篇使用 content_sha256 替代清单行中的整个 file 引用，合并所有 notes 桶后按 id 排序，history 按版本 id 排序。对含 directory、relations、media、notes、history 五个键的对象计算 SHA-256。空数组保留。包含删除状态、原位置、附件及绑定和所有用户关系。排除路径分桶、外层排版、缓存、实例、迁移报告和工作区。旧字段中本来就保存为字符串的 JSON 仍按字符串对待。
- **身份边界**　B02 每次独立迁出各生成一个新文库 UUID 和不同的本机实例 UUID。预览与再次迁出可以按逻辑内容核对。将来同一文库的副本共享文库身份，各自有实例与本机序号。请求 ID 标识一次操作及其不可变输入，远端版本由仓库和版本 ID、父版本及内容摘要标识。两者均不能从本机序号或时间推算。

## 旧表逐项去向

分片中表名对应行数组，每行保留同名列。默认按旧主键或下表所列复合键排序，文本按字节比较。旧整数开关仍为 0 或 1，空值为 null。仅下表注明的字段拆分、派生或退出活动库。未知持久表或列阻止迁出。详见[白名单](../../crates/writer-store/src/drive.rs)及[转换器](../../crates/writer-store/src/file_library/convert.rs)。

| 旧表 | 权威位置及处理 |
|---|---|
| spaces | directory。id、kind、name、sort_order，保留 notes 与 projects |
| nodes | directory。id、space_id、parent_id、kind、name、manual_order、sort_mode、archived、deleted，新增 order_key。保留收件箱、课题、子组与空组 |
| sheets | notes-xx。id、group_id、manual_order、markup、material、favorite、created_at、updated_at、head_rev、deleted，新增 order_key、file。要求 checkpoint_rev 等于 head_rev，省去重复列 |
| checkpoints | 取每篇 head_rev 对应的精确 source 和 objects_json，核对原 checksum。非当前检查点留在旧档案 |
| changes | 逐笔事务留在旧档案，按篇核对 rev、base_rev、tx_id、tx_json、created_at，不提交为新编辑 |
| versions | history。id、sheet_id、rev、label、created_at、order_key、file。原文和对象独立保存。命名版本、恢复前版本等按旧记录身份保留，冲突副本若原为独立笔记仍是独立笔记 |
| objects | 旧顶层对象查询副本。原件从检查点及版本对象树读取，允许旧查询表缺行。保留旧档供核查 |
| unbound_asset_uris | 当前 (sheet_id,rev,sha256) 进入原稿 unbound，其他修订留旧档 |
| assets | media。sha256、mime、byte_len、original_name、created_at。核对文件长度和完整摘要，含未挂载登记项 |
| asset_refs | media。复合键 sha256、owner_kind、owner_id、role。保留独立挂载、内嵌和历史归属 |
| trash | directory。entity_id、entity_kind、original_parent_id、original_order、batch_id、deleted_at，须与已删除稿逐项一致 |
| keywords | relations。id、scope_id、name、match_key、color、favorite |
| sheet_keywords | relations。复合键 sheet_id、keyword_id |
| sheet_goals | relations。sheet_id、words、direction |
| sheet_pins | relations。sheet_id、group_id、slot。组内最多三个不同槽位，移组或删除后不得残留 |
| glue_members | relations。按 chain_id、seq 排序，保留 group_id、sheet_id。每链同组、至少两篇，序号从零连续，成员不能在废纸篓 |
| filters | relations。id、parent_group_id、name、definition_json。检查定义版本与重复的字段 |
| workspace_state | 本机 state。scope 与 payload_json，保留分屏、光标、最近位置等原始工作区信息 |
| schema_meta | 核对版本和旧实例，记录来源版本。排除 local_id、sync_origin_id，不继承旧绑定 |
| sheet_index | 旧搜索派生数据，B02 无笔记索引。将来按当代原稿重建 |
| note_documents | 旧成稿派生副本。将来用同一代原稿及关系重算，不能反向覆盖私密原文 |

**顺序**　nodes、sheets、versions 各自按旧 rowid 先后赋予从 1 开始的 order_key，避免把 ID 字典序当作界面顺序。手动组内按 manual_order、created_at、order_key 升序，稳定地将置顶提前，槽号只限数量。废纸篓按 updated_at 降序，同时间按 order_key 升序。命名版本按 created_at、order_key 降序。其余保留原 sort_mode 及标题、创建和修改时间所需数据。目录缺父节点、环、第四项置顶或重复键均阻断。旧仓库若早已丢失旧设备 rowid，只能保留该版本恢复后的可观察顺序。

**旧档**　另存原始旧库及一致的日志、原备份与依赖池或完整旧仓。报告 archive.per_sheet 以笔记 ID 摘要定位。各篇按修订和必要的附件摘要排序，对每行规范 JSON 前加八字节大端长度并串联求 SHA-256。非当前检查点用 sheet_id、rev、checksum，事务取整行，旧未绑定标记取整行。每组另计行数。摘要不能恢复被删的旧档。额外恢复目录、临时附件及独立剪藏包不自动合并，回到原件处理。备份池、归档、共享块和来源日志的验证顺序分别见[旧档案](legacy.zh-CN.md)、[快照](snapshot.zh-CN.md)和[本机资料](resources.zh-CN.md)。

## 可见范围

| 内容 | 散落原稿 | 单篇原稿包 | Markdown 成稿 | 联合备份 | 普通笔记远端版本 |
|---|---|---|---|---|---|
| 编辑原文、批注、删除标记及完整对象 | 有 | 有 | 成稿过滤，保留应发表的投影 | 有 | 有 |
| 原组、关键词与依赖 | 仅链接 | 本篇组 ID、标签、链接，目标不随包复制 | 按成稿选项 | 全库 | 全库 |
| 附件原件 | 仅摘要 | 仅本篇当前绑定 | 按导出选项 | 全库必要附件 | 全库必要附件 |
| 命名版本、废纸篓、完整目录 | 无 | 仅所选当前稿和本篇状态 | 无 | 有 | 有 |
| 本机剪藏原件、旧引文所指版本与配图 | 无 | 无 | 仅正文主动引用的可见部分 | 联合恢复包含 | 无 |
| 工作区、草稿、投递、授权、回执 | 无 | 无 | 无 | 工作区按备份范围，授权另办，未保存草稿另救 | 无 |

后三列界定已有导出、旧输入与后续 B04、B05 的边界。B02 只提供前两种读取及整库单向迁出。单篇包未经加密，必须保留私密提示。不要将迁出根直接作为同步目录。

## 提交和恢复约定

**已实现的一次性发布**　只写同卷私有暂存目录，分步检查空间，原稿及依赖先刷盘，最后写暂存 CURRENT。独立读取器从盘上重读整库，重算逻辑摘要和分项清单。复核来源、投递锁与目录身份后，使用禁止覆盖的原子重命名发布，再同步父目录。核验前失败或取消没有公开目标。进程崩溃可留下私有暂存目录。发布后同步目录失败属于结果未知，应先核验目标，不自动重试覆盖。预览也完成全量核验，随后丢弃暂存结果。

**B03 的在线协议约定，尚未接入编辑器**　一个文库仅有一个写者和一条有序队列。读者固定同一代并登记保护。每次请求核对编辑前摘要、身份、修订和受影响的结构。跨篇操作要么共同发布，要么共同失败。依赖失败稿的操作暂停，冲突保留待核查。工作区、索引维护不替换内容恢复点。首代固定的本机文件引用在后续写入前须改用不可变引用，不能就地覆盖已发布根所引用的文件。

| 边界 | 可见状态与失败处理 |
|---|---|
| 收到请求，原件或分片未完全落盘 | 仍读旧 CURRENT。保留内存草稿和原请求，介质错误暂停写入 |
| 新根和逐笔回执依赖已落盘 | 仍读旧代。先把完整旧入口保存为 PREVIOUS 并同步，失败不切换 |
| 切换 CURRENT 到父目录刷盘之间 | 加锁重开，按有效入口和回执核实。不凭最新文件名或请求超时认定成功 |
| 已持久发布，通知丢失 | 相同请求 ID 和输入可取原回执，异文拒绝。记录已过期则核对现状，不盲目重放 |
| 已发布后维护 | 保护当前、前代、历史、废纸篓、草稿、撤销和读者固定的所有依赖。回收前重新确认。只保留所有未确认送达和最近 4,096 条已送达回执的策略须在 B03 压测 |

**单篇操作演练**　创建写原稿和笔记分片。编辑生成新原稿并切换引用。移组只变归属与相关排序，新增课题时更新目录。加标签只变关系。删稿变更删除状态、原位置和受影响关系。恢复沿原父组和原位置复原，原父组不可用时按旧端恢复结果核对。以上各次以一次完整根切换为单位。导出只读固定代。已用旧端逐步操作后分别迁出六份快照，证明未再编辑时四次结构变化都复用相同原稿字节与路径。在线写入、掉电后的设备持久性和后台回收仍需 B03 验证。
