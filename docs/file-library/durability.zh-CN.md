# B03　创建打开、写队列、提交边界与文件回收

本记录汇总 B03.01–04、B03.06 与 B03.14 在隔离临时文库中的实现与验收。所有测试均未改动日用文库、默认保存路径或同步配置。核心实现位于 [live.rs](../../crates/sanxiu-store/src/file_library/live.rs)、[disk.rs](../../crates/sanxiu-store/src/file_library/disk.rs)、[publish.rs](../../crates/sanxiu-store/src/file_library/disk/publish.rs)、[gc.rs](../../crates/sanxiu-store/src/file_library/gc.rs) 与 [durability.rs](../../crates/sanxiu-store/src/file_library/durability.rs)。

## 创建、打开与旧端防护（B03.01）

- **显式入口与新实例身份**　`Writer::create` 仅允许在不存在且父目录不属于既有文库、备份或仓库的新位置创建 B 文库，写入 `FORMAT`、首个 `CURRENT` 及独立 `instance_id`。`Writer::open` 要求目标已存在且为本账号私有目录（权限 `0700`），核对 `FORMAT`、`min_reader`、`min_writer`、`required`、`CURRENT` 与 `PREVIOUS`（当 `sequence > 1` 时）。缺失入口、混合目录、未知版本、备份目录或仓库目录均拒绝打开，不会初始化空库。
- **旧客户端拒写保护**　B 文库根目录保留空目录 `library.sqlite/`，令任何试图打开 `library.sqlite` 文件的旧版 SQLite 客户端立即失败；同时在旧端入口 [writer_queue.rs](../../crates/sanxiu-store/src/writer_queue.rs) 接入 `reject_legacy_target`，沿规范路径祖先检查 `FORMAT`、`PACK.json`、目录形态 `library.sqlite/` 及 `manifests/` 结构特征。即使 `FORMAT` 与空目录 `library.sqlite/` 被局部移除，旧端仍拒绝向受损 B 目录或其子目录建库。

## 单一写入队列与读者固定（B03.02–03）

- **跨进程物理互斥**　`Writer::open` 对规范化后的物理根目录取得排他目录租约（`Lease::lock`），通过符号链接别名双开返回 `VaultBusy`，不同文库可并行写入。原写者退出后，另一进程可通过规范路径或别名接管写入，且不会继承已结束写者的旧会话授权。
- **单一写入队列**　写者内部由单一 `head` 互斥锁串行化正文编辑、结构操作、回执维护与回收，不存在绕过队列直接落盘的旁路。
- **无索引读者固定**　`Snapshot::open` 与 `Snapshot::previous` 在读取 `CURRENT` / `PREVIOUS` 前对 `manifests/` 取得共享锁（`disk::guard(..., false)`），固定完整一代的根清单、分片、原稿与资源引用。跨进程读者持有第 `N` 代期间，写者可继续提交后续多代，读者看到的正文、标签与附件始终属于第 `N` 代；写者尝试回收会收到 `VaultBusy`，读者退出后保护自动释放，回收随即成功。

## 单笔提交顺序与 64 组故障边界（B03.04、B03.06）

`disk::write` 严格按以下顺序写盘并同步目录：

1. **资源落盘**（`resources`）：写入不可变附件并同步文件与目录，更新 `local` 清单。
2. **不可变原稿**（`originals`）：仅对内容变化的笔记验证对象、链接与授权，写入 `notes/<bucket>/<sha256>.note.json`。仅改标签或目录元数据时不重写原稿。
3. **变化分片**（`parts`）：仅重写变化的 `directory`、`relations`、`media` 与受影响的 `notes-<bucket>` 分片，不重写全库清单；再次校验全部媒体引用。
4. **回执与根清单**（`receipts`、`root`）：写入不可变回执页、回执清单与新根清单。
5. **前一代与当前入口**（`previous`、`current-ready`、`current-rename`、`directory-sync`）：内容提交先原子替换 `PREVIOUS`，再在同文件系统通过临时文件同步并原子替换 `CURRENT` 与同步根目录；纯回执/会话维护不推进 `sequence`、不替换 `PREVIOUS`。
6. **通知边界**（`before-notify`、`after-notify`）：仅在 `CURRENT` 与根目录完成持久化后向调用方返回确认结果。

`file_library::durability::boundaries_reopen_whole_and_retries_do_not_reapply` 在独立子进程中对 **create（带附件）** 与 **merge（跨篇合并）** 两种操作，在全部 11 个阶段分别注入 `crash`（子进程 `exit(87)`）、`full`（`StorageFull`）与 `io`（读写/刷盘错误，`after-notify` 仅测 `crash`），共 **64 组隔离故障用例**（完整日志保存在本机 `artifacts/file-library-b03/boundaries.log`）：

| 故障阶段 | `CURRENT` 代数 | `PREVIOUS` 代数 | 未确认回执 | 重开与重试行为 |
|---|---:|---:|---:|---|
| `resources`、`originals`、`parts`、`receipts`、`root`、`previous`、`current-ready` | 3（旧代完整） | 2（完整） | 0 | 写入未发布；`crash`/`full` 重开无半成品，旧会话原请求按预期拒接。其中 `previous` 已更新但 `CURRENT` 未替换时，`Snapshot::previous` 仍沿旧 `CURRENT.previous` 找回第 2 代 |
| `current-rename`、`directory-sync`、`before-notify`、`after-notify` | 4（新代完整） | 3（完整） | 1 | 写入已原子发布；`crash`/`full` 重开后以原请求重试补回同一回执，不重复创建或二次合并，确认并关闭会话后 `PREVIOUS` 不被挤掉 |
| 任一阶段 `io` 介质错误 | 冻结不可再写 | 保持可读 | 按提交点 | 立即冻结当前写者并在 `local/FAILED` 落盘失败标记，后续打开写者拒绝继续写入；须通过 `Snapshot::open` 或 `Snapshot::previous` 预览后用 `fork()` 恢复到全新目录 |

另测当前根损坏（`failed_current_is_previewed_and_recovered_elsewhere`）：篡改 `CURRENT` 所指根清单后，`Writer::open` 与 `Snapshot::open` 均失败，但 `Snapshot::previous` 可只读预览上一代并 `fork()` 到全新目录继续写作；向原目录、子目录或已存在目录 `fork()` 均被拒绝，原 `CURRENT` 字节保持不变。

## 可预览、可中断的文件回收（B03.14）

[gc.rs](../../crates/sanxiu-store/src/file_library/gc.rs) 仅从通过完整性校验的 `CURRENT` 与 `PREVIOUS` 图计算可达集合，从不依赖索引：

- **保护范围**：`CURRENT` 与 `PREVIOUS` 的根、全部活动分片、`local`、`report`、回执清单与页、全部现稿（含废纸篓）、全部命名历史原稿、全部已登记资源及附件；`Writer::head` 保护在途写入，`manifests/` 排他锁保护所有跨进程读者。
- **自动回收的元数据路径**：自动 GC 沿用已验证的 CURRENT 代际，只读取并校验 PREVIOUS 的指针、manifest、notes/history、回执及资源元数据来标记可达路径，不再为每次后台回收重新打开并哈希上一代全部正文和附件。指针根、相邻代数、`library_id` 与 `instance_id` 必须一致；无法证明图可达即停止。显式 `preview` / `collect` 仍执行原来的完整代际扫描。
- **预览与复核**：`Writer::preview` 列出 `candidates`、`attachments` 与逐项 `protected` 理由，并绑定当前状态生成 `token`。`Writer::collect` 在持有队列与排他锁时重新扫描核对；候选集合变化即拒绝过期预览。自动回收固定传 `assets = false`，且每次最多清理 256 个不可变元数据/旧原稿文件，附件须显式确认才会删除；PREVIOUS 引用的附件不在自动回收候选中。
- **失败即停与中断恢复**：遇到未知文件、异常命名、符号链接、硬链接、损坏候选项或残留 `.b03-*` 临时文件时立即停止，不执行删除。清理前先通过 `renameat_with(NOREPLACE)` 将本批文件移入私有 `.retired/` 并同步目录，随后删除；若在移入 `.retired/` 后进程崩溃（`collection_stops_on_unknowns_and_restores_interrupted_move`），下次 `Writer::open` 自动先验证并把 `.retired/` 全部恢复回原位，再重新评估可达性。

## 验证命令与当前边界

```bash
cargo test -p sanxiu-store --lib file_library::durability -- --test-threads=1
python3 -I -S tools/read_file_library.py verify <隔离文库目录>
```

**2026-12-26 复跑**　新增 `automatic_collection_preserves_the_previous_notes_and_resources`：第 64 次发布触发自动回收后，一个未保护旧对象确被回收，`Snapshot::previous` 的代数、逻辑摘要、已删除笔记正文、资源引用及附件字节仍完整可读。当前 durability **7/8 通过**；唯一失败 `explicit_format_only_legacy_guard_survives_partial_damage` 已在干净基线 `83a4be4` 以相同断言复现（基线 **6/7 通过**），不是本轮自动 GC 引入的回归。详细同步与输入复核见 [P2P 定点记录](../acceptance/p2p-editing-2026-12-26.zh-CN.md)。

**当前边界**　以上验证运行于 Ubuntu x86_64 + ext4，采用独立子进程退出与测试错误注入模拟崩溃、满盘与介质错误；尚未在物理断电环境、macOS APFS 或接入真实桌面界面后复测（对应 B04、B05.12–13）。
