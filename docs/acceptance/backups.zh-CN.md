# 备份与恢复验收

基于 `6c63e0f`，Linux x86_64，Rust 1.100.1，使用锁定依赖和合成数据。所有操作在临时目录完成。

## T08　来源与保护

手动、升级前、加入前、人工处理冲突前及无法判定来源的历史备份均受保护。已发布合并的重放也从严保护。日常接收和已确认无冲突的自动合并使用日常同步类型。保留旧清单的锁定位，避免老版本误删。备份面板分别标明来源。

- `cargo test --locked -p writer-store --test drive --test documents --test backup_policy` 通过 18 项，覆盖迁移失败重试、旧清单缺字段、未知来源、锁定位与只读保护。
- 隔离加载桌面同步模块，运行 `sync::protocol::tests` 通过 20 项，包括首次加入、日常接收和冲突决策的来源检查。常规工程可运行 `cargo test --locked -p writer sync::protocol::tests`。
