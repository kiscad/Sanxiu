# 设计图、交互样稿与素材

[回到路线图](../../LEARNING_ROADMAP.zh-CN.md)　·　[当前收件箱样稿](../capture.html)　·　[后续读答样稿](../prototype.html)

当前可运行的 GPUI 工作区见[浅色](workspace-light.png)、[深色](workspace-dark.png)和[沉浸模式](workspace-dark-immersive.png)。这三张截图来自[独立桌面测试](../../../tests/desktop/learning.py)的合成文库。以下编号图与 HTML 样稿描述后续规划。

## S2A　收集、阅读与回查

[打开收件箱样稿](../capture.html)。点「收集资料」，只贴链接或再附一段文字，观察两个条目的区别。依次查看 Substack 长文、X 帖子串和微博转发，检查缺帖、缺图和作者归属。可以在一个段落内划选，点「引用到笔记」，切换资料后再从笔记点「回到原句」。窄窗从顶部打开收件箱与笔记，正文可切换沉浸阅读。

样稿只使用虚构材料与临时输入，刷新后清空。它便于评审信息层级和回跳动作，浏览器扩展、真实网站提取、跨段引用、离线持久化和授权仍需原生实现与实测。

## 后续读答

下面这组设计把 S1 的读答、S2B 的选段追问和一次延迟练习串在同一个课题里，用于决定哪些动作值得原生实现。设计图按 1360 × 840 桌面窗口绘制。所有文字、控件和曲线都在 HTML 中排版，便于检验界面层级与交互。应用仍使用 Rust 与 GPUI，样稿没有接入正式文库、排期或模型。

## 如何走一遍

在本地浏览器打开上面的 HTML。保留同目录下的图片和仓库中的图标。当前输入只在本页内存停留，刷新后重置。样稿用固定日期和预置教材演示。另两个课题只展示示例任务。

| 场景 | 试一试 | 关注点 |
|---|---|---|
| [01 今天](01-today.png) | 在 5、20、40 分钟间切换，再回到 20 分钟继续阅读 | 先看清接下来做什么，再看还有什么选择 |
| [02 阅读](02-reading.png) | 改写右边的理解，点定位原句。切窄窗口再展开笔记 | 本人文字、来源、导师示意三者能否分清。追问可以收起 |
| [03 首答](03-attempt.png) | 自己写两句。试着暂停后回来，或连续点三次求助 | 只暂停保留草稿，求助会依次打开方向、支架和示范。主动回看资料也会标成辅助 |
| [04 核对](04-feedback.png) | 看判据、跳回证据、修订、自评和收笔 | 首答不能被修订覆盖，核对采用固定要点，不对输入自动评分 |
| [05 延迟练习](05-transfer.png) | 从收笔页模拟 7 天后，换一道题再请求一级提示 | 学习目标相同、约束有变化。已公开的演示题不能充当真实未见题 |

**建议观察。** 先让使用者不看说明完成一遍。记录从看见页面到首次动作的时间、误点、想退出却找不到入口、从证据返回后重读多少内容。最后请他复述自己的笔记、作者原话、导师意见各是什么。若他无法分辨，先改标识与布局，不能只换颜色。

## 交给原生界面的参数

| 项 | 明亮主题样稿 | 原生适配 |
|---|---|---|
| 文字和背景 | 深墨 #192D31、次字 #596860、纸白 #FDFCF9、边栏 #F4F5F1 | 根据明暗和对比度按语义替换，避免将正文压在纹理上 |
| 交互层级 | 松绿 #145E55、选中背景 #E3EEEA、引文赭色 #9E4C28 | 主按钮、选中、引用、警示分别有形状或文字，所有输入与操作都要有焦点态 |
| 字号 | 主标题 30–35、阅读 18、控件 14–16、元信息 13–14 逻辑像素 | 首选用户设定字族。样稿以思源宋体和黑体对应的 Noto CJK 为主，字体差异会影响换行 |
| 留白 | 以 4 和 8 为步长。首页侧栏 224，阅读主文约 688，侧注 310–410 逻辑像素 | 原型约 940 像素切为单区。原生按内容所需最小宽度、字体、缩放与窗口实测决定 |
| 反馈 | 合书后只剩题面与答区。揭示后先看首答，再看出处与判断依据 | 切换不要清除草稿，也不要把焦点留在隐藏区域。输入法、读屏与高对比须原生复验 |

## 重建离线手册

在仓库根目录执行 `uv run docs/learning/build_handbook.py`。已有 Python 3.10 以上与 `markdown-it-py==3.0.0` 时，也可以直接执行 `python3 docs/learning/build_handbook.py`。

- `artifacts/learning-plan/Sanxiu.html` 内嵌路线图、开发规格、附录、图像及两份交互样稿。浏览器打开后，点左上角「体验资料收件箱」。窄窗点顶部「试收件箱」。
- 同目录的 `Sanxiu-capture.html` 和 `Sanxiu-prototype.html` 分别是独立的收件箱与读答样稿。三份 HTML 都可以离线打开。点击外部文献需要联网，源码引用需要本地仓库。
- 输出目录由 Git 忽略。改动 Markdown、图或样稿后重新生成。检查目录跳转、图像放大、两份交互样稿和窄窗布局，确认打开时没有网络请求。

## 图文出处

- [小绿瓶](../../../apps/writer/assets/sanxiu.svg)是散修的矢量图标，轮廓参考[掌天瓶的动画形象](https://k.sina.com.cn/article_7244938450_1afd4fcd200100o49q.html)，瓶身叶纹化成书页和露滴。线性图标取自项目现有的 gpui-kit-assets 0.13.0，Lucide / Feather 许可全文内嵌于样稿源码末尾。
- RC 章节参考 [OpenStax, University Physics Volume 2, §10.5](https://openstax.org/books/university-physics-volume-2/pages/10-5-rc-circuits) 的理想充电模型。说明文字、题面与示范答案为自编。曲线按 `Vc/V = 1 − exp(−t/RC)` 重新绘制。固定电压比例 k 在 0 与 1 之间时，达到它的时间为 `−RC ln(1−k)`，因此能用不同于 63.2% 的阈值做第二题。
- [首页远山插画](ridge.png)保存在 `docs/learning/figures/ridge.png`，使用内置 image_gen 生成。仅作为首页的装饰背景，移动焦点进入资料和作答时退出。以下是此次生成的完整提示。

```text
Use case: illustration-story
Asset type: a very wide, low panoramic editorial illustration inside a Chinese personal study desktop application's welcome strip. Landscape 3:1, full bleed, no frame.
Subject: Chinese ink landscape of a high craggy forested ridge with a few windswept pines rising out of a pale sea of mist, a tiny winding stairway up a sharp distant peak, a single tiny vermilion sun in the fog above. One very small ivory egret in flight against the dark teal mountainside, as a subtle discovery. Layered receding mountains disappearing into the distance. Evoke the pleasure of wandering and studying by oneself.
Composition critical: Place main peak, dark pine silhouettes, steeply climbing path, sun, and all fine detail in RIGHT HALF of image, around 70 percent across. Left 40 percent is almost completely blank light ivory rice-paper mist with only the faintest pale distant peaks near the bottom. Far-left edge fades to solid warm ivory #faf8ef. At far right, cropped bold dark pines. No foreground objects at left.
Style: A beautiful contemporary reinterpretation of a Song dynasty shanshui painting in the form of a Japanese woodblock print and silkscreen poster. Rich tactile drybrush and subtle hand-printed textures, sophisticated editorial clarity. Restricted palette of dark forest blue-green ink, jade and celadon middle layers, warm light ivory paper dominating, a small flat cinnabar red sun. Large shapes, asymmetrical and quiet. Calm daylight.
No writing, no letters, no text, no stamp, no people, no interface, no ornate structures, no buildings, no night sky, no border.
```
