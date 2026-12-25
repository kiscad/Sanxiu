# B02　独立找回一篇笔记和核验整库

将 [read_file_library.py](../../tools/read_file_library.py) 单独带走。它只使用 Python 3.9 及以上标准库，在 Linux 或 macOS 本地目录运行，不需要散修、Rust、SQLite 接口、笔记索引或网络。以下命令读取已经停止写入的 B 文库副本。使用可信的私有工作目录，按实际情况替换路径和笔记 ID。

**原稿含批注、删除标记等私密材料。** 文库、单篇包、目录清单和终端输出都应按私密资料保管。提取的是编辑原文。对外分享请先经过成稿过滤和人工检查。校验和可用于发现内容损坏，不能证明提供者的身份。

## 有完整文库

```bash
umask 077
reader=/path/to/read_file_library.py
library=/path/to/B
python3 -I -S "$reader" verify "$library"
python3 -I -S "$reader" list "$library"
python3 -I -S "$reader" read "$library" '笔记ID'
```

1. `verify` 核对 FORMAT、CURRENT、根清单、引用分片、逐篇原稿、命名历史、本机状态、迁移报告、附件和剪藏文件的摘要与长度。检查主要目录和关联关系，重算整库逻辑摘要。仅在成功后输出 JSON 计数。notes 包含废纸篓，versions 为保留版本条数，assets 为登记的笔记附件数。剪藏目录数据库按完整文件核对，内部资料关系由[迁出模块](resources.zh-CN.md)验证。验收对象限本代清单列出的内容。
2. `list` 执行相同检查，另输出 directory、relations、media、notes 和 history。按 `notes[].id` 选稿，保留 `created_at` 用于核对链接。同组手动顺序以 manual_order、created_at 和 order_key 核对，置顶再按组内位置处理。notes 数组按 ID 排列，分组顺序不要直接照搬数组位置。原稿相对路径见每条记录的 `file.path`。
3. `read` 仅沿入口、根、目标分片和本篇文件读取，输出 UTF-8 原文，不改变换行或在末尾补字符。即使附件损坏，仍可单独尝试抢救文字。此命令不证明整库完整，也不导出对象载荷。需要表格真值、图片说明和脚注内容时请使用原稿 JSON 或单篇包。
4. `library.sqlite` 在 B02 输出中是空的保护目录，避免旧程序初始化同名文件。移走的应是旧库和索引，保留该空目录。缺少 CURRENT 时不能根据最高修订、文件日期或目录扫描推断哪一份是当前稿。转用下一节的独立检查。

## 只有一篇原稿

```bash
python3 -I -S "$reader" inspect /path/to/sample.note.json
python3 -I -S "$reader" extract /path/to/sample.note.json
```

`inspect` 校验后输出完整原稿 JSON。独立原稿无法证明当前目录、修订是否最新、是否已删除。标准错误列出原稿依赖的资源摘要，未在磁盘上尝试猜测附件归属。`extract` 只返回 source 的字节。请保留原文件，提取的文字无法独立复原结构对象。

检查对象时将 start、end 作为其所属文本的 UTF-8 字节起点与终点，包含起点、不包含终点。脚注与批注切换到子文档重新计数。Table 的 rows 中只把 is_placeholder 为 false 的单元格视为真实输入。bound 为已绑定资源，unbound 中地址按文字保留。阅读器不会打开外部链接。遇到未知必需能力、非 xl-v1 标记、未知对象、字节断点非法、嵌套超过 16 层、重复 JSON 键、错误校验和或超过 64 MiB 的 JSON 文件时停止，不回写或修复来源。

## 带走一篇完整稿件

```bash
bundle=/path/outside-library/new-note-pack
python3 -I -S "$reader" pack "$library" '笔记ID' "$bundle"
python3 -I -S "$reader" verify-pack "$bundle"
python3 -I -S "$reader" inspect "$bundle/note.json"
```

目标父目录要已存在，目标本身必须尚未创建并位于文库外。工具使用私有权限逐件排他写入，最后写 SHA256SUMS 并重读验证。空间不足或中断可能留下私有的不完整目录。请保留原件，重新选择一个未使用的位置，不会自动合并或覆盖已有内容。

- note.json 与当前原稿文件字节一致。PACK.json 含本篇元数据、标签、链接依赖和有效资源绑定。assets 按完整摘要放置附件，原名只作元数据。README.txt 包含离线阅读方法及隐私警告。
- 仅复制本篇非历史且实际绑定的附件。未绑定地址、历史专用附件、链接目标笔记、工作区、剪藏原件和授权都不携带。原组 ID 只作标识，包不含完整文库目录。
- `verify-pack` 独立校验文件清单、原稿摘要、绑定和每个附件，也会报告额外文件。无需原文库。此包未加密。校验成功后如需保存，请保留整个目录。

## 用事先保存的迁移报告复核

```bash
python3 -I -S "$reader" compare "$library" /path/to/saved-migration.json
```

保管一份可信的 `local/migration.json` 副本，也可以提供同一来源、另一轮迁出的报告。工具先独立核验当前文库，然后重算每篇、每个保留版本和每张目录、关系、媒体表的摘要，最后比较整库逻辑摘要。比较范围不含本机授权、工作区和剪藏内部数据。使用当前库自带的报告只能检查自身一致性，无法发现两次转换都遗漏的内容。

一致返回退出码 0 和 differences 为 0 的 JSON。差异返回非零，在标准错误列出分组、匿名编号和变化类型。编号为笔记 ID、版本 ID 或表名的 UTF-8 字节的 SHA-256。added 表示当前文库多出一项，missing 表示缺失，changed 表示内容变化。整库摘要变化独立列一项。报告和文库本身损坏会直接报错。错误信息仍可能包含文件名，请在对外反馈前检查。

## 独立回归

在项目根运行 `python3 -B tests/file_library/test_reader.py -v`。[合成样本](../../tests/file_library/test_reader.py)由测试手工组装，不调用转换器。通过 Python 隔离模式调用脚本，覆盖组合字符、CRLF、七类对象、表格占位、嵌套 16 层及越界、重复对象 ID、同稿复用的两个命名版本、未绑定和历史资源、脱离原库恢复、独立报告差异、缺失引用、错误摘要、未知能力、非法锚点、损坏资源、额外文件、符号链接、硬链接和管道。未接入日用库。
