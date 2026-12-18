# 散修 · 两台 Linux 电脑接力写作

按 **Ctrl+Shift+S** 打开「文库同步」。也可以按 F10 选择「文库同步」，或在「偏好设置」里点「同步」。初始状态只在本机保存。两台电脑各自打开本机的 Vault，建议安装同一版本的散修。

| 场景 | 选择 | 运行条件 |
| --- | --- | --- |
| 在两台电脑之间手动交接 | Google Drive | 两端安装 rclone，使用同一个 Google 账号和桌面 OAuth 客户端 |
| 已有 Linux VPS，想自动接收修改 | VPS / SSH | 两端能用 OpenSSH 密钥登录同一主机，远端有私人可写目录 |
| 大量图片或存储空间有限 | 任意一种，保持手动同步 | 交接前后各点一次「立即同步」 |

每个 Vault 可以切换同步目标。两种方式的同步记录独立，选择其中一种作为日常工作目标即可。**一次同步以整个文库为单位**，适合接力编辑。两端各自改过内容时会要求选择版本，即使改的是不同笔记也会如此。

## 第一次交接

1. 在内容最完整的电脑 A 上打开同步，按下文配置 Google Drive 或 SSH。填写同步名称，默认是 `main`。不同文库请用不同名称。
2. 点「立即同步」。远端为空时，选「使用本机版本」，再点「确认上传」。等「已上传文库快照」出现。记下「上次同步版本」的八位摘要。
3. 在电脑 B 上打开一个单独的本地 Vault。选择相同的服务、账号或 SSH 目录，填写完全相同的同步名称，再点「立即同步」。核对远端摘要，选择「使用远端版本」并点「备份并替换」。如果只看到「创建远端文库」，请取消并检查配置，以免发布另一份文库。
4. 等待更新完成，确认 A 的笔记、标签和附件可用。在 B 上修改一篇笔记，再点「立即同步」。回到 A 后先同步再开始编辑。

只改了本机，散修会上传新版本。只有远端变更时，散修会在本机备份后接收。两端相同时显示「已是最新版本」，不会再上传一份。检查前先完成表格、批注、标签、输入法预编辑等尚未确认的内容。

## 用 Google Drive

[![连接 Google Drive 和打开配置目录](editor/sync-drive.png)](editor/sync-drive.png)

1. 两台电脑都安装 [rclone](https://rclone.org/install/)，确保桌面应用可以从 `PATH` 或 `~/.local/bin/rclone` 找到它。可用 `rclone version` 查看版本。
2. 建议先[创建自己的桌面 OAuth 客户端](https://rclone.org/drive/#making-your-own-client-id)。在 Google Cloud 项目中启用 Google Drive API，配置 OAuth 同意屏幕，创建类型为 **Desktop app** 的客户端，下载 JSON。处于 Testing 状态时要把登录账号加入测试用户。rclone 正在停用共享客户端，未提供个人配置时尝试的默认客户端可能无法使用。
3. 在同步面板选择「Google Drive」→「打开配置目录」，将下载的文件命名为 `client_secret.json` 放入。另一台电脑也放入相同的客户端 JSON。分别点击「连接 Google Drive」，在浏览器中登录并同意授权。登录本身不会上传文库。
4. 返回散修并按上面的步骤同步。文件保存在 Google Drive 根目录下的 `Sanxiu/`。让应用创建目录，避免手动创建重名文件夹。

散修要求 [Google 的 drive.file 权限](https://developers.google.com/workspace/drive/api/guides/api-specific-auth)。[rclone 对权限范围的说明](https://rclone.org/drive/#drive-file)指出，可访问的文件与 OAuth 客户端有关。两台电脑即使登录相同账号，使用不同客户端也可能看不到对方的快照。先检查账号和客户端，避免因权限问题重新初始化远端。

登录凭据由 rclone 刷新。Google 可能要求再次授权。对外部用户开放且仍处于 Testing 的应用，使用 Drive 权限时刷新令牌通常 **7 天**到期，详见 [Google OAuth 令牌有效期](https://developers.google.com/identity/protocols/oauth2#expiration)。如授权过期，点「本机退出登录」后重新连接。退出会移除本机散修的 rclone 登录文件，保留客户端 JSON、云端文件和另一台电脑的会话。

## 用 VPS / SSH

[![填写远端 SSH 目录和同步名称](editor/sync-ssh.png)](editor/sync-ssh.png)

两台电脑都需要 OpenSSH 客户端。VPS 需要提供可执行命令的 Linux shell、GNU find、mktemp、sha256sum、ln 等常用工具，目录所在文件系统要支持硬链接。仅开放 SFTP 的账号无法使用。建议使用普通账号和专用私人目录。

举例，假设目录为 `/home/alice/notes`。非默认端口、独立密钥或 IPv6 地址可以在本机 `~/.ssh/config` 中用别名配置，按实际情况替换示例值。

```sshconfig
Host my-notes
    HostName vps.example.org
    User alice
    Port 2222
    IdentityFile ~/.ssh/id_ed25519
    IdentitiesOnly yes
```

先在两台电脑的终端分别执行 `ssh my-notes`。首次连接时通过可信途径核对主机密钥指纹。需要密钥口令时，先让桌面会话的 SSH agent 加载密钥。再检查非交互登录和远端工具。

```bash
ssh -o BatchMode=yes -o StrictHostKeyChecking=yes -o PreferredAuthentications=publickey my-notes \
    'command -v sh find sha256sum mktemp ln wc cat'
```

散修使用 [OpenSSH 的严格主机密钥检查和批处理模式](https://man.openbsd.org/ssh_config#StrictHostKeyChecking)，不会在窗口里收集 SSH 密码或私钥。若主机密钥变更，请向 VPS 提供方核实。

在「VPS / SSH」里填写 `my-notes:/home/alice/notes` 或 `alice@host.example.org:/home/alice/notes`。目录必须是绝对路径，每段可用英文字母、数字、下划线、点和短横线。不能用根目录、空格、波浪号或相对路径。首次确认上传时会尝试创建目录。已有目录请自行确认权限。

### 自动同步和关闭窗口

- 每台电脑先完成一次手动同步，再点「启用 SSH 自动同步 · 10 秒」。该选项按本机文库保存。切换目标并点「立即同步」会关闭原目标的自动同步。
- 应用运行时约每 10 秒检查一次。编辑后至少空闲 2 秒，等待本地保存完成，并关闭弹窗和子编辑器。连续输入、网络速度、文库大小都会影响延迟。应用退出后不会在后台运行。
- SSH 连接失败会在约 30 秒后重试。遇到冲突、快照损坏或历史缺失时，自动同步暂停。按 Ctrl+Shift+S 查看，解决问题并成功手动同步后恢复。
- 正常关闭时，如果自动同步有效且本机有待上传内容，会先尝试发送。失败时本机内容已保存，可以手动重试，或再次关闭离线退出。正在传输时，可等待结束后再关闭。短时间内需要换机时，建议主动点「立即同步」并核对版本。
- 更换文库目录或在原路径换入另一份数据库时，可能需要重新配置。来自另一台电脑的快照不携带自动连接授权。

## 分歧、备份和恢复

**有分歧时先保留双方的内容。** 在同步页核对笔记数量、八位摘要和 UTC 时间。笔记数包含废纸篓。两台电脑的时钟可以不同，时间只用于帮助辨认。若两边都有要保留的修改，请先取消，在各自电脑导出改过的笔记，再决定哪份作为工作版本。散修不会自动逐字合并。

- 「使用本机版本」将本机文库发布为新的同步版本，远端旧文件保留。
- 「使用远端版本」将替换本机整个文库。散修先校验快照、附件和当前本机版本，再为原文库生成受保护的本地备份。校验或备份失败会停止替换。可用 F10 打开文库备份，预览并恢复笔记副本。
- 确认前后如果发现内容已变化，请重新点「立即同步」。取消传输时，已经发布的完整版本会保留，下次同步会重新检查。
- 如果误选了版本，可以从 Google Drive 网页或通过 scp 下载保留的旧 `.bundle`，用下面的命令恢复到独立空目录。命令不会打开当前文库，目标目录已有文件时会拒绝覆盖。

```bash
writer restore-bundle "$HOME/Downloads/previous.bundle" "$HOME/Notes/recovered"
WRITER_DATA_DIR="$HOME/Notes/recovered" writer
```

## 数据范围与空间

同步包含文库中的分组、课题、笔记正文、内嵌对象、关联附件、标签、置顶、历史和废纸篓。外部目录和链接指向的本地文件不会随链接复制。字体、窗口布局、偏好设置、本地备份、登录凭据和 SSH 配置留在本机。不要再让其他同步工具覆盖正在使用的 SQLite 数据库或 WAL 文件。

每次发布新内容都会生成独立完整快照，正文和历史记录会压缩。附件随每个快照保存。远端旧快照和接收前生成的锁定备份不会自动清理，**请关注两端磁盘和云盘配额**。旧快照包含已删除笔记的历史。不要重命名或单独删除远端快照，缺失中间版本会中断同步。如需归档，先停用两端自动同步，确认双方一致、另存完整备份，再使用新同步名称建立新历史。确认新历史可用后，将旧历史整组归档。

快照传输使用 Google Drive 或 SSH，散修未对快照做端到端加密。SHA-256 校验用于发现损坏，无法验证远端管理员身份。请只使用自己信任的私人存储。单份快照上限为 64 GiB，单条记录最多 64 MiB。校验、解包和备份还需要本机临时空间。

配置目录以 `$XDG_CONFIG_HOME` 为准，未设置时使用 `~/.config`。散修在其中使用两个独立目录。

| 相对路径 | 内容 |
| --- | --- |
| `ulysses-rust/google-drive/` | 个人客户端 JSON 和专用 `rclone.conf`。令牌以本机可读明文保存，登录文件权限为 0600，目录为 0700。请勿分享或放入文库。 |
| `ulysses-rust/sync/` | 每份本机文库的目标、同步名称、自动同步选项和上次共同版本。 |

## 开发验证

```bash
cargo test --workspace --locked
cargo build --release -p writer --locked
python3 -B tests/desktop/drive.py target/release/writer
python3 -B tests/desktop/ssh_sync.py target/release/writer
```

桌面脚本使用 Xvfb、xdotool、Pillow 和私有 D-Bus 会话。可用 `--xvfb` 和 `--icd` 指定 Xvfb 路径与 Vulkan 驱动。脚本在临时目录模拟 rclone 和 SSH 远端，不使用个人账号或原有文库。真实账号验收应先用测试 Vault 完成首次上传、另一端接收、双端冲突和恢复副本。
