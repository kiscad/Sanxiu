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
