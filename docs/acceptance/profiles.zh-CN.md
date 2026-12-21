# 开发环境、日用环境与候选版本验收

## T05　选择环境

普通构建默认使用开发环境。需要日用构建时用 `cargo build --locked --release -p writer --features daily`。两种构建可用 `SANXIU_PROFILE=dev` 或 `SANXIU_PROFILE=daily` 显式选择环境，拼写错误会在打开文库前退出。开发环境的窗口、工具栏和应用标识分别带 Dev、DEV 和 .Dev。若需要两个桌面入口，分别安装开发版为 `writer-dev`、日用版为 `writer`，使用[开发入口](../../apps/writer/packaging/io.github.kiscad.Sanxiu.Dev.desktop)和[日用入口](../../apps/writer/packaging/io.github.kiscad.Sanxiu.desktop)，共用图标。

| 数据 | 开发环境 | 日用环境 |
| --- | --- | --- |
| 默认文库 | $XDG_DATA_HOME/sanxiu-dev | $XDG_DATA_HOME/ulysses-rust，兼容 writer 旧目录 |
| 全局配置目录 | $XDG_CONFIG_HOME/sanxiu-dev | $XDG_CONFIG_HOME/ulysses-rust |
| 文库内的偏好、缓存 | preferences.dev.json、.sync-cache-dev | preferences.json、.sync-cache |

未配置 XDG 时，分别使用用户主目录下的 `.local/share` 和 `.config`。全局配置目录包含 `vault.json`、`sync/` 和 `google-drive/`。开发环境没有旧文库自动回退。即使显式指定同一文库，日用版保存的凭据和自动连接授权也不会被开发版继承。两个环境显式选择同一路径时，正文与备份会共用。在合成文库测试时始终使用独立的 HOME、XDG 目录与 WRITER_DATA_DIR。

新文库根目录、设置目录在创建时使用 0700，设置文件使用 0600。已有文库根目录允许组或其他用户访问时，桌面启动需确认，偏好设置内再次选择才能打开。命令行写入会停止。核实权限后可为单次操作设置 `SANXIU_ALLOW_SHARED_VAULT=1`。应用不改动已有文库目录的权限。

2026-12-21 在 Linux x86_64、Rust 1.100.1 验证。用以下命令覆盖两个构建、配置重启、旧文库选择、显式路径、共享权限、模拟 Drive 凭据、自动同步授权和缓存隔离。测试仅使用临时目录。

```bash
RUST_FONTCONFIG_DLOPEN=1 cargo test --locked --offline -j 3 -p writer-store --lib -p writer --bin writer --test cli --test profiles
RUST_FONTCONFIG_DLOPEN=1 cargo test --locked --offline -j 3 -p writer --features daily --test profiles
```

第一组通过 128 项，第二组通过 2 项。

## T06　版本核对和本机诊断

`writer --version`、`writer -V` 和界面 F12 显示同一份版本信息。比较设备时先看 `source`，它按固定顺序计算 Cargo 配置与锁文件、桌面程序源码和资源、工作区库及随附原生依赖的 SHA-256。再看 `build`，它还包含 Rust 编译器、目标、构建模式和启用的应用特性。需要核对实际二进制字节时使用候选构建生成的文件校验和。版本信息另列当前环境、数据库可升级范围、写入版本和仓库格式范围。

`writer doctor` 不打开文库，不运行外部命令。报告中的图形信息来自环境变量，字体信息来自标准目录中有限数量的文件名，SSH agent 检查套接字是否存在，SSH 和可选 rclone 检查可执行文件。它不验证 GPU、字形实际回退、密钥解锁或网络连通性，也不打印路径、令牌或正文。

2026-12-21，Linux x86_64、Rust 1.100.1，以下命令通过 134 项测试与严格 Clippy 检查。测试对空路径和模拟 schema 1 文库运行信息命令、非法参数、非 UTF-8 参数，核对旧数据库逐字节不变、目录未增加文件。另用隔离 PATH 中可写标记文件的假程序验证 `doctor` 未调用它们，并检查 F12 和 CLI 使用同一份版本信息。

```bash
export RUST_FONTCONFIG_DLOPEN=1
cargo test --locked --offline -j 3 -p writer --bin writer --test cli --test profiles --test recovery_cli --test vault_lease
cargo clippy --locked --offline -j 3 --no-deps -p writer -p writer-store --all-targets -- -D warnings
```

## T07　候选构建

在每台目标机器上选择同一份干净 Git 提交，分别运行[候选脚本](../../apps/writer/packaging/candidate.py)。需要预先缓存依赖时可先运行 `cargo fetch --locked`，也可省略下面的 `--offline`。Linux 开发机缺少 fontconfig.pc，测试时仅对构建进程使用了 `RUST_FONTCONFIG_DLOPEN=1`。

```bash
out=$(mktemp -d)
python3 -B apps/writer/packaging/candidate.py build "$out/linux" --offline -j 3
python3 -B apps/writer/packaging/candidate.py verify "$out/linux"
python3 -B tests/packaging/test_candidate.py
```

默认产生日用候选。开发版加 `--profile dev`。构建会拒绝未提交的改动和未跟踪文件，从指定提交归档构建所需的工作区源码、锁文件、测试和资源，逐文件比对 Git 清单。独立的源码和最终输出目录避免运行中的开发构建替换候选文件。Cargo 中间缓存可复用，参见 [Cargo 构建缓存配置](https://doc.rust-lang.org/cargo/reference/config.html#buildbuild-dir)。

每份结果包含 `writer`、图标与入口、`source.tar`、`source.SHA256SUMS`、`release.json` 和 `SHA256SUMS`。把三个候选目录同时交给 `verify`，它逐份验文件，核对提交、源码、版本、环境与兼容范围，允许目标架构、编译器和二进制摘要不同。校验和用于检测损坏，不能代替分发签名。请只运行自己构建或来源已确认的文件。

2026-12-21 在 Ubuntu x86_64、Rust 1.100.1 上用独立副本构建两次。该开发副本的提交为 `f67620183689fc1efa91e153292fe3b421f36cc8`，源码归档 999 项，两次输出相同。

| 检查 | 结果 |
| --- | --- |
| 源码 ID | `7bb01d106dfa13d06861d44c8ec47eb9b9a8ad679ba903d3b8165ef7d313a4fa` |
| 构建 ID | `01425f0300a68269c673` |
| writer SHA-256 | `073c92997cf259def15869c9185cde27e86b02d68e6650de1387dacd04db2617` |
| 格式保护 | 协议 24 项、r3_store 29 项、repository 2 项通过。新版本数据库禁止写入，未知提交格式会中止发布及离线恢复 |
| 脚本边界 | 3 项通过，覆盖缺源码、缺资源、缺版本、损坏、工作区有改动、模拟异构目标、源码不一致 |

还需在 Omarchy 及 macOS 原生构建后比较三个同提交候选，验证真实安装、启动和交接。表中结果只对应上述开发副本。

### 2026-12-22　复核候选中的源码

`verify` 以只读方式打开 Git 生成的未压缩归档，不执行其中的程序。核对归档提交号、关键模块、文件数量、逐文件摘要、图标和桌面入口。按 [build.rs](../../apps/writer/build.rs) 的输入顺序重新计算源码 ID，与版本记录比对。跨平台比较还要求完整源码清单相同，包含测试与打包脚本。

[回归测试](../../tests/packaging/test_candidate.py)覆盖外层校验和仍正确，但归档无效、缺少模块、提交号、清单、文件数、程序源码标识、图标或启动器不一致的情况。使用此前 `30d8778` 和 `bdd05ea` 的真实候选分别复验通过。校验通过只说明材料相互一致，仍需独立核实构建来源。签名与安装见[受控更新](updates.zh-CN.md)。
