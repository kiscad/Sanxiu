# B05　独立多机同步协议、冲突合并、回退演练与切换评审

2026-12-25 · B05.01–B05.08、B05.15–B05.17 核心引擎与评审材料已完成隔离验证；真实 SSH/Drive 远端网络、自动交接、物理断电与多平台桌面实机取证（B05.09–B05.14 实机部分）保持待验。

所有开发、三机接力与回退演练均在隔离临时目录进行，**未改动任何日用文库、旧同步仓库或线上账号配置**。

## 一、独立远端协议与本地内容寻址仓（B05.01–02）

| 模块 | 路径 | 核心规则 |
|---|---|---|
| 远端版本格式 | [sync.rs](../../crates/writer-store/src/file_library/sync.rs) | `RemoteVersion`（`kind: "sanxiu-remote-version"`, `format: 1`）按规范化 JSON 表达笔记、墓碑（`tombstones`）、命名历史、目录、关系与附件；`logical_sha256` 独立于分片、路径与索引，仅改标签/删除/换行/绑定均可识别；**绝不携带**本机回执、工作区、草稿、凭据、`capture-v1` 或 `cache/index.sqlite` |
| 本地内容寻址仓 | [repo.rs](../../crates/writer-store/src/file_library/sync/repo.rs) | `LocalRepo` 以 `REPO_FORMAT` 标识独立 B 仓库并拒绝与旧 `library.sqlite` / 旧 v1/v2 同步文件混写；按 SHA-256 复用未变对象（改 1 篇仅上传 1 个对象）；原子 CAS 更新 `HEAD`；支持 `export_offline_bundle` 与 `restore_offline_bundle`（无需祖先重放、移开仓库后独立校验恢复，等长篡改立即拒绝） |

## 二、本机绑定、安全发布、保护接收与三方合并（B05.03–08）

| 模块 | 路径 | 核心规则 |
|---|---|---|
| 本机身份与绑定 | [binding.rs](../../crates/writer-store/src/file_library/sync/binding.rs) | 存于 `local/sync-binding.json`（`0600`），绑定 `environment_id`、`library_id`、`instance_id`、规范路径与 `(dev, ino)`；保存和重建索引不掉绑定，复制/恢复/换路径/切环境立即失效且拒绝嵌套 |
| 安全发布与在途恢复 | [engine.rs](../../crates/writer-store/src/file_library/sync/engine.rs) | `publish_confirmed` 先固定第 `N` 代并在上传前持久化 `in_flight`；断连/丢回执重试先查远端，已接受直接收尾不重复建分支；他端抢先发布返回 `Diverged` 保留双方 |
| 接收前保护与三方合并 | [engine.rs](../../crates/writer-store/src/file_library/sync/engine.rs) | `preview_receive` 基于 `(base, local, remote)` 区分自动接收、跨机删除（墓碑防离线设备复活旧稿）、一端改正文+一端加标签自动合并，以及必须人工决策的冲突（`BothEdited`、`EditVsDelete`、`NoCommonBase`）；`apply_receive` 复核本机与远端均未变化后，先创建已校验 `ManualProtected` 接收前备份再应用，支持 `KeepLocal` / `KeepRemote` / `KeepBoth`（冲突副本新 ID + 递归重赋对象 ID + 不复制置顶） / `Cancel` |
| 基线保护与仓库整理 | [engine.rs](../../crates/writer-store/src/file_library/sync/engine.rs) | `preview_repo_prune` / `apply_repo_prune` 保护 `HEAD` 及全部活动绑定基线；`controlled_repo_rebuild` 先做受保护备份再重建干净仓库 |

## 三、迁入预检与三种回退演练（B05.15–16）

[switch.rs](../../crates/writer-store/src/file_library/sync/switch.rs) 提供：
1. **迁入预检（`migration_preflight`）**：盘点笔记/附件/剪藏、检查完整性与在途发布，估算旧库 + 新库 + 备份并存峰值（约 3 倍当前分配量），存在阻断项时 `ready = false`。
2. **回退情形 1（无 B 新增内容）**：`verify_rollback_no_new_content` 核对 `logical_sha256` 未变即可安全切回旧指针。
3. **回退情形 2 & 3（有 B 本机或远端改动）**：`rollback_reverse_to_legacy_sqlite` 先落盘受保护 B 备份，再将 B 文库反向转换为全新旧版 SQLite 文库（含 `library.sqlite`、附件与重绑的 `capture-v1`），逐篇比对原文与对象后才算通过，原 B 文库保持不变。

集成验证：[file_library_sync.rs](../../crates/writer-store/tests/file_library_sync.rs)（5 项通过，覆盖 B05.01–08、S09 三机接力 + 第四目录 D 离线恢复续写，以及 B05.15–16）。

---

## 四、切换评审材料（B05.17）

### 能力与实测状态总表

| 领域 | 状态 | 依据与说明 |
|---|---|---|
| 格式规范与独立 Python 读取器（B01–B02） | **已通过** | 21 张旧表去向完备；5,911 份检查点旧库迁出后新工作库仅 37,051 B；无网络离线恢复 7/7 通过 |
| 安全保存、64 组故障边界与空间回收（B03） | **已通过（Linux ext4 子进程注入）** | S03 10 万次改写稳定在 1.10 MiB（旧受控 SQLite 52.39 MiB）；停笔确认 P95 173.0 ms（≤ 350 ms）；S05 长稿写入仅为 SQLite 的 1/48–1/128 |
| 无索引启动、可丢弃索引、资料、联合备份与空间解释（B04.01–05、07–13） | **已通过（存储引擎）** | S04 万篇无索引首开 3.02 ms（仅 8 文件）；7 次共享备份单份物理去重逐一恢复；外部篡改可检出 |
| 万篇快开检索延迟（B04.14） | **优于旧版、距进阶目标尚有差距（96.7 ms vs ≤ 60 ms）** | 拆表 + 两阶段扫描后 P50 88.2 / P95 96.7 ms（优于 B01 SQLite 102.8 ms），压到 ≤ 60 ms 需倒排/trigram 预筛 |
| 桌面窗口接入与原生输入（B04.06、B04.14、B05.13） | **未测** | 当前无头环境缺少 `fontconfig` 桌面构建依赖，需在 Ubuntu / Omarchy Wayland / Apple Silicon macOS 实机完成 |
| 独立同步协议、三方合并、墓碑与离线 D 恢复（B05.01–08、B05.14 引擎） | **已通过（本地文件仓）** | 5 项集成测试覆盖增量上传、丢回执恢复、自动合批、冲突副本、离线删稿不复活、仓库整理重建与 D 离线续写 |
| 真实 SSH / 加密仓与自动交接（B05.09–11） | **未测 / 暂不支持** | 需真实远程主机与弱网/休眠实测；原加密仓严禁静默降级（Google Drive 同步已完全移除） |
| 物理断电与 macOS APFS 持久性（B05.12） | **未测** | 仅完成 Linux ext4 子进程故障注入 |
| 迁入预检与三种回退（B05.15–16） | **已通过（隔离演练）** | 反向转换至全新旧版 SQLite 文库并逐篇核对原文/对象/附件/剪藏通过 |

### 评审结论与建议

- **当前结论**：**继续维持旧版 SQLite 作为日用默认文库，不切换日用路径。**
- **阻断日用切换的 4 项前置条件**：
  1. 在索引层引入 trigram / 字符倒排预筛，将 S04 万篇快开 P95 从 96.7 ms 压至 ≤ 60 ms；
  2. 在具备桌面构建环境的 Linux / macOS 实机接入 `apps/writer` 窗口并完成 B04.06、B04.14、B05.13 实窗验证；
  3. 在真实 SSH 主机与加密 SSH 仓上完成 B05.09–B05.11 传输与自动交接验证（Google Drive 同步已移除）；
  4. 在目标文件系统（Linux ext4 + macOS APFS）补齐 B05.12 断电持久性取证。
- **紧急停用与回退办法**：任何时候均可直接保留既有 `library.sqlite` 日用路径；若在隔离 B 试用中已产生新稿，先执行 `rollback_reverse_to_legacy_sqlite` 生成带校验备份的全新旧版目录，核对无误后再继续旧版使用。
