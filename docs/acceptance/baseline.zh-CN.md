# T01 · 开发基线与修复前的对照

2026-12-21，Ubuntu 24.04 x86_64，`rustc 1.100.1 (20ddd0171 2026-11-25)`。工作区原有改动按存储、桌面同步和研究清单保存为 `abc93d1`、`6c171f3`、`6c63e0f`，提交后没有遗漏的未跟踪文件。以下精确版本的 Git 树即完整清单，包含资源、锁文件、内置 dotLottie 和独立实验子模块的 Git 指针。应用构建无需检出实验子模块。

| 检查 | 结果 |
| --- | --- |
| 版本 | `6c63e0fdb73ffb35e2061dc886f753106f5f2da7` |
| Git 树 | `aa30f2ce017769a94671e9177b2927363b2f4c28`，1,107 条 |
| 完整清单 SHA-256 | `e50dfeb52cfec57b6352efb48bcbabf77ed70a97d880a51f74506fec7fa491b9` |
| Cargo.lock SHA-256 | `cbe921ca040334488a37162167424a7353c0d5f3ea41df1caa392f9ba7519f51` |
| Linux release SHA-256 | `3920001019d6c7a7bf21940b64b4cf9f07c22229dc9805058abcd752c7da609e`，独立归档源码构建与原产物一致，共用依赖缓存 |
| 工作区 | 格式检查通过，413 个测试通过，0 失败，1 个大库用例默认跳过 |

## 复跑

从包含该提交的完整仓库执行。离线构建需要已有锁定依赖。不同系统、编译器和链接器的二进制摘要可能不同。

```bash
set -eu
rev=6c63e0fdb73ffb35e2061dc886f753106f5f2da7
work=$(mktemp -d)
git ls-tree -r --full-tree "$rev" > "$work/manifest"
sha256sum "$work/manifest"
git archive "$rev" | tar xf - -C "$work"
export RUST_FONTCONFIG_DLOPEN=1 CARGO_NET_OFFLINE=true
(cd "$work" && sha256sum Cargo.lock && cargo fmt --all -- --check &&
 cargo test --workspace --locked && cargo build --release --locked -p writer &&
 sha256sum "${CARGO_TARGET_DIR:-target}/release/writer")
bash docs/research/readiness/replay.sh
```

[复跑脚本](../research/readiness/replay.sh)固定使用上述提交的源码和探针。这里的通过表示复现旧行为。正式安全测试在新版本执行，断言方向相反。

| 旧行为 | 本次实测 |
| --- | --- |
| 修订号相同，正文已换 | 第二句柄看到 `VWXYZ中文`，另一端换成 `ABCDE中文`，两者修订均为 1。旧编辑预期 `V0XYZ中文`，错误落盘为 `A0CDE中文` |
| 冲突时保留两份 | 置顶 2 篇可发布，置顶 3 篇时预览有 1 个冲突，执行被拒，远端新增 0 |
| 改组名和改正文 | 两端修改互不影响，旧版仍报结构冲突，正文冲突数 0 |
| 7 次接收，附件保持 64 MiB | 新增 7 份锁定备份，轮换清除 0 份，附件 469,762,048 字节，总增长 481,326,925 字节。独立测试远端增量为 496,904 字节，8/8 快照可恢复 |
