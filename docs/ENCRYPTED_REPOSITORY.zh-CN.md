# 可选的加密 SSH 仓库

适用于个人多机共用一个 SSH 文件夹。服务器只需已有的 SSH 和文件工具，无需运行散修或保存恢复密钥。**默认关闭，当前为实验功能**。仅支持新版客户端的独立 SSH 目录和离线副本。Google Drive 沿用原有格式。

## 第一次建立

在可信的电脑上执行。示例中的 `mini` 是已核对主机密钥的 SSH 别名。先在主机准备本人可用的独立空目录，建议 0700。恢复密钥文件必须另存，避开同步目录、本地文库、共享目录和云盘。建议将离线副本保存在加密移动介质或密码管理器里。

```sh
writer check-ssh mini:/srv/sanxiu-private
writer generate-repository-key /offline/sanxiu.agekey
writer init-encrypted-ssh /offline/sanxiu.agekey main mini:/srv/sanxiu-private
```

最后一条只写入加密标记并回读校验，不上传笔记。复制输出的完整 `age+<32 位指纹>+mini:/srv/sanxiu-private` 到「同步 → SSH 文件仓库 → 远端目录」。同步名称填 `main`，核对预览，再确认创建。只有首次明确确认后才能自动交接。

其他电脑安装新版散修，使用本机匹配的开发版或日常版环境。通过独立安全渠道取得同一份恢复密钥，执行下列命令。核对输出的指纹和首台电脑一致，填写相同的完整地址和同步名称，选择加入并核对标题。可以使用不同的本机 SSH 别名指向同一目录。

```sh
chmod 600 /offline/sanxiu.agekey
writer import-repository-key /offline/sanxiu.agekey
```

密钥文件是一行标准 age PQ 身份，可读该文件者即可访问仓库。导入后各环境分别在本机配置目录的 `repository-keys/<指纹>` 保留 0600 副本。密钥内容不进入启动参数、同步设置或服务器。导入密钥不会绑定文库。**所有恢复密钥和本机密钥副本都丢失时，无法从加密仓库恢复历史**。仍可从可用的本机文库或独立备份重建新仓库。

## 保护边界和代价

| 项目 | 行为 |
| --- | --- |
| 正文、标题、附件、索引和来源提示 | 客户端通过 age v1 流式加密，下载后完整解密、验证文件名绑定，再走原有版本与内容校验。 |
| 版本关系、内容摘要和设备标签 | 用 [RFC 5297 AES-SIV](https://www.rfc-editor.org/info/rfc5297/) 确定性认证加密逻辑文件名。通过 HKDF-SHA-256 从标准身份文本派生独立的文件名密钥。 |
| 服务器可见 | 目录路径、SSH 身份、访问时间、文件种类、大小和数量、同一密钥下的文件复用、公开密钥指纹和同步名的截断摘要。简单同步名可被猜出。设备时间、版本数和变更规模可能由这些信息推测。 |
| 去重与带宽 | 同一密钥和同步名下相同块沿用同一文件名。重用前须回读并验证密文，无法直接把明文摘要交给主机做批量校验。加密有额外传输、临时磁盘和 CPU 开销，单文件仍受 SSH 的 64 GiB 上限约束。 |
| 检索与本机 | 在本机继续检索。本机数据库、附件、缓存、恢复文件和备份沿用原有格式，建议开启全盘加密。SSH 账号或服务器失陷仍可能导致历史被删、隐藏或回滚，应另存独立离线副本。 |
| 密钥共享 | 同一密钥持有者均可发布。来源提示不证明作者身份。撤销设备时需换钥、换目录并收回该设备的 SSH 权限。 |

线上的 `04-<同步名摘要>-<指纹>.bundle` 是加密标记。`05-<Base32>.bundle`、`.object`、`.origin` 是加密后的不可变条目。没有标记、密钥错误、混入旧数据或格式未知时会停止。旧客户端不了解加密格式，切勿让其访问此目录。不要删除 `age+` 前缀尝试排障。不得把历史明文仓库与加密仓库混放。旧目录和备份中的明文不会因新仓库启用加密而消失。

依赖版本由 Cargo.lock 固定。age 0.13 的库文档仍将 1.0 之前的实现标为测试阶段。该组合未做独立安全审计，建议首先使用测试文库，保留可恢复的独立备份。

## 迁入、备份和轮换

以下离线命令只处理本机独立目录，目标目录必须尚不存在。先在所有设备暂停写入，确认各设备已同步或已分别备份，保留完整 SSH 目录副本。以下路径是示例，操作应在可信的本地文件系统上执行。密钥材料始终与仓库分开。

### 从明文仓库迁入

```sh
writer archive-repository ./plain-copy ./plain-archive
writer verify-archive ./plain-archive
writer encrypt-repository /offline/old.agekey ./plain-archive ./encrypted-live
writer verify-encrypted-repository /offline/old.agekey ./encrypted-live
```

把 `encrypted-live` 整个目录原样复制到服务器的新路径，复制完成前不允许任何设备连接。该目录已经具有加密标记，不再执行初始化。原本存在的各同步名和版本号不变。用 `import-repository-key` 的指纹前缀拼接新 SSH 地址，各设备按「加入」重新检查仓库。原仓库、旧客户端登录权限和明文备份需分别处理。

### 普通仓库里的手动偏好记录

迁入时以前发送的偏好记录和普通数据块一起加密保存，包括不被笔记快照引用的记录。它们的时间分组只存在于加密文件名内，不生成公开的分组标记。加密仓库禁用在线收发偏好，加入和恢复文库也不会自动更改本机设置。笔记同步仍可照常使用。

解密完整归档会恢复原来的偏好对象、摘要和短码。若需要重新使用这些记录，可在可信的私有环境中用 `writer migrate-repository ./recovered-plain ./new-plain` 从已验证归档生成普通仓库副本。将其作为独立的普通仓库绑定后，再从「同步 → 查看近期记录」核对短码、选择字段并应用。此操作生成明文副本，切勿上传到加密仓库或不可信主机。只恢复一份笔记快照不会带出这些独立记录。

### 归档及独立恢复

```sh
writer archive-encrypted-repository /offline/old.agekey ./encrypted-copy ./encrypted-archive
writer verify-encrypted-archive /offline/old.agekey ./encrypted-archive
writer decrypt-repository /offline/old.agekey ./encrypted-archive ./recovered-plain
writer verify-archive ./recovered-plain
writer verify-repository ./recovered-plain main
```

`encrypted-copy` 是从服务器完整复制的当前目录。归档新增只用于备份的 `06-0000000000000000-01.bundle`，用 AES-SIV 保护完整文件清单的摘要。已归档的目录不能直接接收同步。归档校验能发现归档后缺失的整个分支。归档之前已被服务器隐藏的历史仍需要另一个可信副本才能比对。

`decrypt-repository` 会在本机写出含所有历史的**明文归档**，不要把它放入远端目录。可在「从本地副本恢复」里查看各分支、逐一恢复到新文库，或用 `restore-bundle` 恢复选中的文件。恢复每个版本时仍需保留相邻数据块。仅为了日常检查时，使用验证命令即可，无需发布明文目录。

### 更换密钥

```sh
writer generate-repository-key /offline/new.agekey
writer rotate-repository-key /offline/old.agekey /offline/new.agekey ./encrypted-archive ./rotated-live
writer verify-encrypted-repository /offline/new.agekey ./rotated-live
```

换钥会重新加密每个条目，包括所有历史与附件。上传到全新的远端目录，并按新指纹重新加入。确认新设备已成功恢复历史后再处理旧目录和账户。旧密钥仍可打开旧副本，泄露过的明文及旧密文无法远程撤回。需要保留旧归档时也要单独保管对应密钥。

### 中断处理和磁盘空间

- 迁入和换钥在目标目录旁创建私有的 `.sanxiu-resume-*` 目录保存已完成的密文。中断后用同一来源、目标路径和密钥重跑。程序校验每个已完成条目与来源的内容一致才会复用。检查点损坏时会停止，改用全新目标路径可重新开始。
- 导出、归档、恢复和验证都不会覆盖已有目录。目标可见前需通过完整历史回读。强制终止可能遗留 `.sanxiu-convert-*` 临时目录。确认没有转换仍在运行、路径与内容确属此次操作后再清理。
- 临时目录和解密输出包含明文，应位于可信的加密磁盘上。即使是检查或换钥也需要在临时卷写入完整副本，换钥时要为两份解密副本以及单次快照重组预留空间。目标文件系统需支持硬链接和不可覆盖的目录发布。

## 隔离验收记录

Linux 合成文库跑过以下用例。未访问个人配置、远端主机或真实文库。

- 两端交换完整快照和分块索引，加入、正文修改、附件下载与复用、在线核验、错误密钥、错误文件绑定、截断、无标记和明文降级拒绝。
- 通过 CLI 入口迁入包含两个同步名、四个版本、三个分支顶端、来源提示与附件的文库。删除来源环境，只在新环境保留加密归档与密钥。逐一恢复所有版本，核对逻辑摘要及附件，轮换后旧密钥不能读取新仓库。完全移除一个仍可独立成图的叶节点后，归档校验拒绝。
- 中断后重跑复用字节相同的密文，损坏的检查点拒绝发布。没有在真实断电条件下测试。
- 在 `tests/sync/ssh_loopback.py` 中通过真实 OpenSSH 客户端、仅监听回环地址的临时服务和临时 SSH 密钥，检查加密标记初始化、不可覆盖与新环境密钥导入。尚未在 macOS、Omarchy、Tailscale 或实际远程服务器上实测。
