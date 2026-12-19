# dotLottie v2 在散修中的接入审查

## 结论

散修已有内容寻址资源库，适合把 `.lottie` 当成不可变二进制附件保存。现有 `writer-store::AssetStore` 使用 SHA-256、临时文件、`fsync`、原子重命名和 `asset_refs` 引用关系，能够复用到 dotLottie 资产。

当前实现先复用独占一行的 Markdown 图片入口。拖入 `.lottie` 文件会插入图片式源文本，编辑器校验 dotLottie v2 的 ZIP、manifest、画布、帧率和帧数。正式渲染链路固定采用仓库内锁定版本的 `dotlottie-rs + ThorVG`，使用 ThorVG CPU 引擎把矢量动画绘制到受控尺寸的像素目标，再生成 GIF 和逐帧 PNG 显示缓存。`*.poster.png` 只作为原生帧准备期间的即时占位图，`dotlottie-lab` 产生的旧 GIF 不会被当作最终渲染结果。`.lottie` 文件始终是归档源，GIF 和 PNG 只是可重建的显示缓存。

当前实现已经覆盖导入识别、v2 元数据校验、ThorVG 动态预览、后台缓存、逐帧控制和静态占位。拖入的文件会变成内容寻址的 `asset://<sha256>.lottie` 引用。图片区域按阅读列宽度展开并保持动画画布比例，避免因图片本身的固有尺寸而缩成窄列。帧缓存生成期间会显示明确的“正在准备帧”状态，完成后可以播放、暂停、上一帧、下一帧和最大化阅读面板。

## 建议的源语法

```markdown
![从 ZB-H1 到 PP overlap](asset://<64 位小写十六进制>.lottie)
```

`asset://` 只允许指向本地资源库中的哈希对象。不要把用户提供的绝对路径、远程 URL 或任意相对路径直接交给动画渲染器。导入时登记以下元数据。

- `mime = application/zip+dotlottie`
- `original_name` 保留用户文件名
- `byte_len` 保存字节数
- 当前只登记 `role = dotlottie`。poster、GIF 和逐帧 PNG 都是按内容哈希命名的可重建缓存，不单独占用资产引用
- 解析 `manifest.json`，要求 `version` 为 `"2"`，至少包含一个 animation
- 保存画布宽高、帧率、总帧数和动画 ID，供布局与资源限制使用

## 组件边界

### writer-store

继续使用 `WriterStore::import_asset_for_sheet` 将拖入文件写入内容寻址仓库，再用 `AssetStore::register_asset_ref` 记录 sheet 引用。保存修订时会按 `asset://` 源引用重建 sheet 级引用，`purge_trashed_sheets` 可在保留期结束后永久删除 trash 及其引用，之后调用 `gc_orphans` 回收孤儿。新增一个纯校验函数读取 `.lottie` ZIP 的 `manifest.json`，不执行其中脚本，也不解压到用户可控路径。对压缩包设置总展开大小、文件数、单文件大小和路径规范检查。校验失败时不要登记引用。

### writer-core

已有 `ObjectKind::Image` 可承载封面图，但动画应有独立语义，避免把 `.lottie` 当普通位图处理。建议新增：

```rust
DotLottie { asset: Option<AssetHash>, poster: Option<AssetHash>, caption: String }
```

对象仍绑定到原文的半开字节范围。`display_badge`、复制、删除、撤销和导出都要保留对象身份与资源引用。

### writer-ui

当前入口位于 `editor_element.rs` 的 standalone Markdown image 分支。`preview.rs` 识别 `.lottie`，`writer-io::dotlottie` 负责安全读取元数据，`editor_element.rs` 显示 GIF、采样帧或 poster 和动画信息。点击预览仍会回到源文本编辑。最大化目前扩展编辑器内的阅读面板，不创建独立系统窗口。

## 渲染器选择

`dotlottie-rs` 是 LottieFiles 官方 Rust runtime，提供 dotLottie v2 容器读取、动画控制、帧定位和 ThorVG 渲染器。散修把其源码锁定在 `vendor/dotlottie-rs`，构建脚本只启用本地 ThorVG CPU 后端，不在编译时下载 wgpu 或浏览器依赖。`writer-io::dotlottie::ensure_dotlottie_preview` 在后台创建 `Player`，设置软件渲染目标，逐帧调用 `set_frame` 与 `render`，并将像素编码为显示缓存。

性能边界由三层保证。ZIP 校验和元数据解析通过 GPUI background executor 完成，ThorVG 生成任务限制并发数，编辑器主线程只读取已经完成的缓存并替换图片资源。缓存带有源文件 SHA-256 和 ThorVG 版本标记，资产不变时不会重复渲染。后续可以把同一 `Player` 直接接入 GPUI 的 GPU 纹理目标，保持同一 dotlottie-rs + ThorVG 语义和缓存协议。

## 安全与资源限制

- 只接受 dotLottie v2，拒绝未知扩展名和外部 URL。
- 默认禁止图片、音频、脚本、表达式和外部字体，除非经过明确的资源白名单。
- 导入前限制压缩包字节数、展开总大小、文件数、动画尺寸和总帧数。
- 动画渲染放在后台任务，限制并发数，并对并发等待设置超时。编辑器主线程不执行 ZIP 解析或 ThorVG 绘制。
- 缓存键使用资产 SHA-256 和 ThorVG 缓存版本。当前显示缓存固定使用初始动画、受控尺寸和最多 24 个采样帧。
- 资产引用随 sheet 事务提交，先保证 blob 持久化，再写 SQLite 引用。
- 备份、恢复、GC 继续依赖 `asset_refs`，删除笔记前先解除引用。

## 验收清单

1. 导入同一 `.lottie` 两次只产生一个内容地址对象。
2. 关闭网络后仍能展示 poster，并能从库恢复动画元数据。
3. 缺失资源、损坏 ZIP、错误 manifest 和超限动画显示明确降级状态。
4. 删除、撤销、重做、备份、恢复不会产生悬挂引用。
5. 编辑器输入和滚动不因动画渲染阻塞。
6. 相同资产和渲染参数得到相同 poster SHA-256。

