# 五个使用日的本地试用表

先做[发布阻断检查](../CAPTURE_ACCEPTANCE.zh-CN.md#capture-release)，再决定是否使用个人文库。表里只留数字和分类代码。正文、链接、账号、设备名、浏览器参数和真实资料 ID 都不用填。脚本仅用 Python 3 标准库，读取指定的 CSV 并打印 Markdown 表格。它不访问文库、网络或浏览器。

## 第一次使用

在仓库根目录执行。把空表复制到自己机器的私有目录，填写副本。重复执行时 `cp -n` 会保留已有记录。

```sh
umask 077
mkdir -p "$HOME/.local/share/sanxiu-trial"
cp -n docs/learning/capture_trial/template.csv "$HOME/.local/share/sanxiu-trial/daily.csv"
```

每次先填前六列，结束后补结果。五个使用日内的**每次尝试**都要留一行，失败和仅入队也算。某次尝试需要手工补救，就更新原行的最终范围、耗时和补救列。之后再次主动收藏同一篇文章时，另起一行并沿用同一渠道内的编号。隔天复读、划线或引用时回填原行。固定测试集、合成输入、参考产品和手工基线各用单独文件。

```sh
python3 -B docs/learning/capture_trial/summarize.py "$HOME/.local/share/sanxiu-trial/daily.csv"
```

如果另有同样格式的手工基线，在命令后加 `--baseline "$HOME/.local/share/sanxiu-trial/manual.csv"`。报告会分别列出两组，比较时先核对样本和期望范围是否相近。表头保持原样，保存为 UTF-8 的逗号分隔文件。直接汇总仓库里的空表可预览输出，所有渠道均为待验证。

## 如何填一行

| 列 | 取值与口径 |
|---|---|
| `day` | 第 1–5 个实际使用日。没有发生尝试的日子另外注明，报告只数有尝试的使用日 |
| `site` | `x`、`weibo`、`substack`、`web` |
| `device` | `linux`、`mac`、`other`。版本和登录条件可另记在个人试用记录里 |
| `entry` | `extension` 扩展、`selection` 浏览器选区、`app` 应用内、`manual` 手工基线、`other` 其他入口 |
| `item` | 自编 1–8 位数字，前导零会忽略。同一渠道中重复保存同一份资料时编号相同 |
| `want` | 事先选 `link` 链接、`selection` 选段、`post` 单帖、`thread` 整串、`repost` 转发链、`article` 全文。除链接外，有必需配图时在末尾加 `+img` |
| `got` | 在本地核实后填实际范围，沿用上一列的代码。缺少必要语境、段落或顺序时填 `partial`。未存下填 `none`。仍待入库填 `pending`，核实后更新 |
| `gestures` | 实际触发或确认保存的手势数，含快捷键、点击等。未能触发填 0 |
| `active_s`、`total_s` | 从触发到能继续浏览的主动秒数、到最终结果的总秒数。后者含等待和补救。`pending` 的总秒数留空，其他均必填 |
| `repair_min`、`issue` | 无补救填 0，有补救填正数分钟，例如 15 秒填 0.25。主要问题可选 `access` 访问、`transfer` 投递、`text` 正文、`image` 图片、`context` 语境、`read` 阅读、`find` 查找、`other` 其他，无则留空 |
| `later` | 可空。`read` 后来主动复读、`mark` 划线、`comment` 写短评、`cite` 引入笔记、`offline` 断网从笔记回到正确原句。多个用 `+` 连接，例如 `read+cite+offline` |
| `observed_days` | 已观察的整天数，当天为 0。第五天复盘和一周后回查时更新 |
| `find`、`find_s` | 凭半句话定位正确版本与原句填 `hit`，失败填 `miss`，都记实际耗时秒数。未测两列都留空 |
| `unread_reason` | 尚未复读可选 `time` 时间不足、`forgot` 忘记、`lost` 找不到、`quality` 材料有缺口、`interest` 兴趣变化、`other` 其他。第五天尽量记录两项真实原因，之后读过就清空 |
| `blocker` | 平时留空。出现一次即暂停对应入口。`lost` 确认后丢失、`vault` 错库、`attribution` 错引或归属错、`claim` 误报全文、`egress` 未授权外发、`secret` 泄漏凭据、`edit` 阅读误写笔记、`restore` 恢复不完整却报成功、`other` 其他阻断 |

## 怎样读报告

- 按期望保存要求实得范围相符，附带额外图片可以。想存整串只拿到单帖、想存正文只拿到链接、想保留必要图片却缺图都算失败。补救完成计入按期望保存。一次完成还要求仅一次手势且补救时间为零。
- 主动秒数按全部尝试取中位数。仍在排队的尝试保留在成功率分母中，单列数量，暂不纳入总秒数中位数。补救次数按发生过补救的尝试计数。问题和未复读原因按行统计，复读、划线、短评和引用按不同资料统计。`0/0` 表示还没有可评分的尝试。
- 每渠道至少 5 次、两项保存率均达 80%、主动中位数不超过 5 秒，才提示保存指标达到建议值。待入库未核实或样本不足时显示待验证。发现阻断项时按[验收手册](../CAPTURE_ACCEPTANCE.zh-CN.md#capture-release)处理。
- 第五天对照手工做法选出最值得修的环节，一周后再测“半句话找原句”。结合[个人试用记录](../TRIAL.zh-CN.md)复核本人是否主动复读、引用和断网回查。脚本没有办法核实真实材料的内容、意图或授权，也不会自动宣布通过发布验收。

运行合成数据测试可用 `python3 -B -m unittest discover -s docs/learning/capture_trial`。
