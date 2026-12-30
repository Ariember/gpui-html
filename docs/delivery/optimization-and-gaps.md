# 优化路线与未完成项清单

> 返回：[文档中心](../README.md) · 里程碑清单：[分阶段实现与交付清单](milestones.md) · 实测报告：[Windows 实测报告](../records/benchmark-report.md)

基线版本：提交 `fc406c4`（2026-12-30，独立工作区 `gpui_html`）  
定位：对照 [设计规格](../README.md#快速导航)、[M0–M5 里程碑](milestones.md) 与 [Windows 六标签验收方案](../verification/windows-benchmark.md)，系统盘点当前代码在**渲染效果、运行时性能、交互体验、交付与验收**四个维度的短板、已知缺陷与后续推进计划。

---

## 1. 当前基线总览

截至 `fc406c4`，项目已完成以下核心主干：

- **渲染管线升级**：从 `blitz-paint` 中转改为直连 `blitz-dom`（[paint_sink.rs](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs) + [text_extract.rs](../../crates/gpui-html-engine/src/blitz_adapter/text_extract.rs)），移除绘制全局锁与图层上限；GPUI 侧支持无光晕 SDF 圆角矩形、四边样式边框、高斯内外阴影、线性/径向渐变近似、Bezier 路径、OpenType 字体匹配与回退链、下划线避让降部与省略号截断。
- **静态预览与多标签回收**：打通 `HtmlSession` / `HtmlView` / `Worker` 一热一温冷存淘汰、覆盖槽、`Stamp` 版本取消、受控 `ProjectRoot` 与 `ResourceResolver`、六页离线语料和 `html-gallery` 示例宿主。
- **可选交互子系统**：独立辅助进程 `gpui-html-script-host`（QuickJS-NG 0.18 / `rquickjs` 0.15）支持受信版本授权、匿名管道 IPC、Windows Job 清理、最小 DOM 子集、受限事件循环、超时/OOM/爆栈保护及无 helper 降级。
- **自动化验证与快速基准**：全特性工作区测试通过，并完成 `fc406c4` 之前的 B/C/D 组各 1 轮快速实测（`official_eligible=false`）。

距离**高保真浏览器渲染效果**及**达到 M5 切换默认后端门槛**，仍存在下文第 2–5 节列出的具体差距。

---

## 2. 渲染与视觉效果优化点

### 2.1 真实 HTML 报告高频内容缺口（优先级最高）

真实业务与智能体生成的 HTML 报告普遍包含内联 SVG 图表、Base64 图片、现代图片格式与外置相对样式表，目前仍存在明显空白或失真：

| 编号 | 现状与代码锚点 | 影响 | 建议方案 |
|---|---|---|---|
| **R-01** | **内联 `<svg>` 完全不渲染**：[text_extract.rs](../../crates/gpui-html-engine/src/blitz_adapter/text_extract.rs#L291-L295) 遇到 `svg` 仅写 `NeedsBrowser` 诊断，画布留白 | Mermaid 流程图、SVG 统计图、内联图标全为空白 | 引入静态子集解析（如 `usvg` 禁脚本与外链），小图标转 `DrawOp::Path`，复杂静态图按预算做有界局部栅格化，不触发全视口回读 |
| **R-02** | **图片格式与 `data:` URI 受限**：[Cargo.toml](../../Cargo.toml#L27) 仅启用 `png`/`jpeg`；[images.rs](../../crates/gpui-html/src/images.rs#L151) 拒绝含 `:` 的 `src` | WebP、GIF（静态首帧）及内嵌 `data:image/png;base64,...` 无法显示 | 增开 `image` 的 `webp`/`gif`（仅首帧）；在 `images.rs` 受控白名单解析 `data:image/{png,jpeg,webp,gif};base64,...` 并纳入单图与解码预算 |
| **R-03** | **无 `width`/`height` 属性图片强制变形**：[mod.rs](../../crates/gpui-html-engine/src/blitz_adapter/mod.rs#L125-L126) 注入 `width: 300px` 与 `aspect-ratio: 2 / 1` | 未标明尺寸属性的本地图片与自然宽高比不一致，发生拉伸或裁切 | 在文档解析/布局前先读取图片文件头元数据（不解码像素），将真实固有尺寸回填给 Blitz 布局后再排布 |
| **R-04** | **同 `src` 多尺寸复用失真**：[images.rs](../../crates/gpui-html/src/images.rs#L148-L150) 按 `src` 去重，先出现的小图会覆盖后续大图 | 同一图片同时作为缩略图与大图展示时，大图被小尺寸变体放大糊掉 | 同一 `SceneSnapshot` 按 `(src, 目标档位尺寸)` 或取同页最大显示尺寸作为解码目标，再由 GPU 缩放 |
| **R-05** | **`DrawOp::Image.opacity` 被忽略（现成缺陷）**：[paint_sink.rs](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs#L1390-L1410) 已输出 `opacity`，[paint.rs](../../crates/gpui-html/src/kit/paint.rs#L740-L750) 以 `..` 忽略 | `img { opacity: ... }` 或半透明容器中的图片始终以 100% 不透明绘制 | 在纹理上传/变体缓存键中纳入量化透明度，或在 GPUI 图元/着色支持时透传透明度 |
| **R-06** | **不支持 `background-image: url(...)`**：[paint_sink.rs](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs#L700-L702) 仅处理 `GenericImage::Gradient` | 背景图、封面卡片背景完全不可见 | 扩展协议支持背景图片绘制（含 `background-size`/`position`/`repeat` 常用子集），复用现有 `ResourceResolver` 与图片解码池 |
| **R-07** | **组件层不加载本地相对 `<link rel="stylesheet">`**：[text_extract.rs](../../crates/gpui-html-engine/src/blitz_adapter/text_extract.rs#L297-L300) 直接报 `ResourceDenied`，仅 [fixtures.rs](../../examples/html-gallery/src/fixtures.rs#L6-L129) 针对示例硬编码替换 `./styles.css` | 宿主直接加载多文件 HTML 报告时页面无样式 | 在 `gpui-html` 源预处理阶段基于 `ResourceResolver` + `OpenOptions.base` 受控解析本地相对样式表，累计计入 `1 MiB` CSS 上限并拒绝外链与 `@import` 远程地址 |

### 2.2 CSS 图形、变换与排版保真度

| 编号 | 现状与代码锚点 | 影响 | 建议方案 |
|---|---|---|---|
| **R-08** | **`transform` 旋转/倾斜仅对 `Path` 生效，且命中区未逆变换**：[paint.rs](../../crates/gpui-html/src/kit/paint.rs#L49-L62) 用 `Transform::bounds` 取 AABB；[paint_sink.rs](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs#L1693-L1696) 跳过 `has_3d` 矩阵；[lib.rs](../../crates/gpui-html-protocol/src/lib.rs#L353-L361) `HitRegion` 缺少逆矩阵 | `rotate()`/`skew()` 会把矩形、图片和文字画成放大的正向框；`translate3d(x, y, 0)` 直接失效；变换后按钮点击偏位 | 对纯 2D 平移等价的 3D 矩阵（如 `translate3d(x, y, 0)`/`scale3d`）提取 2D 分量；为 `HitRegion` 补齐逆变换矩阵；对带旋转/倾斜的填充与边框退化为变换后的 `Path` 绘制，对含文字/图片的复杂旋转块采用有界局部合成或明确诊断 |
| **R-09** | **渐变与特效近似痕迹**：`radial-gradient` 以 20 层圆角矩形堆叠（[paint_sink.rs](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs#L857-L880)），非正圆时呈胶囊状；斜角多色标 `linear-gradient` 切 28 条纯色多边形（[paint.rs](../../crates/gpui-html/src/kit/paint.rs#L902-L945)）；`conic-gradient` 仅取首色标；`opacity < 1` 逐子节点乘 alpha；`text-shadow` 无模糊；缺 `filter`/`backdrop-filter`/`mix-blend-mode`/`clip-path` | 大面积背景出现色带与几何偏差；半透明重叠元素透底；复杂卡片视觉还原弱于浏览器 | 径向渐变改用真实椭圆路径或有界小尺寸梯度纹理采样（单张几十 KiB 级，按资源池记账）；斜角多色标渐变按停靠区间插值细分或走梯度纹理；记录受限特性诊断提示 |
| **R-10** | **跨行行内盒首尾片段判断缺失**：[text_extract.rs](../../crates/gpui-html-engine/src/blitz_adapter/text_extract.rs#L1264-L1265) 恒设 `first_fragment: true, last_fragment: true` | 折行的 `<code>`、`<mark>`、`<span>` 每一行左右都画封口边框和圆角 | 跨行聚合同一 `node_id` 的所有行片段，仅首片段设 `first_fragment = true`，末片段设 `last_fragment = true` |
| **R-11** | **行内元素横向 `padding` 被截断**：[text_extract.rs](../../crates/gpui-html-engine/src/blitz_adapter/text_extract.rs#L1224-L1226) 将左右视觉扩展截断至 `4.5px` | 较大内边距的行内标签、徽章与相邻文本拥挤或边框截短 | 评估与上游 Blitz/Parley 行内占位对齐，或对明显带 `padding` 的行内标签按盒模型准确扩展并防止遮挡邻字 |
| **R-12** | **`letter-spacing` 选区与命中偏移**：[selection.rs](../../crates/gpui-html/src/kit/selection.rs#L334-L364) 逐字素绘制，但 `Geometry.line` 仍存未加字距的布局 | 带字距的标题/标签拖选高亮与鼠标光标位置对不上 | 在 `Lines::offset` 与 `Lines::highlight` 中当 `spaced_glyphs` 非空时改用记录的字素位置查表计算 |
| **R-13** | **圆角裁剪不彻底**：[inherit_rounded_clip](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs#L134-L163) 仅把圆角传给贴边矩形/图片，`DrawOp::PushClip` 本身仍为直角 | 含 `overflow: hidden` + `border-radius` 的卡片中，内部表格、偏位子块或长文本可能露出圆角外 | 评估 GPUI 圆角裁剪能力或为圆角容器边缘补遮罩/路径裁剪策略 |

---

## 3. 运行时性能与流畅度优化点

以下三项改动成本低、收益直观，且直接对应 [native-rendering.md](../design/native-rendering.md#4-文字排版可见区滚动与图像复用) 中已设计但尚未接通的机制：

| 编号 | 现状与代码锚点 | 瓶颈说明 | 优化方案 |
|---|---|---|---|
| **P-01** | **滚动未复用 `coverage` 预取区**：[text_extract.rs](../../crates/gpui-html-engine/src/blitz_adapter/text_extract.rs#L653-L661) 已提取上下各半屏预取，但 [session.rs](../../crates/gpui-html/src/session.rs#L895-L914) `scroll_to` 每次都递增 `epoch` 通知 Worker 全量 `render()`；[view.rs](../../crates/gpui-html/src/view.rs#L124) 使用旧 `scene.viewport` | 每次滚轮刻度都要经历 UI → Worker → 全量提取/校验/图片映射 → UI 全量重塑，高刷屏滚动有明显延迟 | 对无 `sticky`/`fixed` 偏移变化（或 UI 端可直算偏移）的静态页，只要目标视口仍在 `scene.coverage` 安全带内，UI 直接按实时 `scroll_x/y` 重绘，仅在逼近边界（如剩余 < 25% 屏）时异步请求 Worker 续取 |
| **P-02** | **`prepaint` 每帧重跑 `GpuiBackend::prepare`**：[view.rs](../../crates/gpui-html/src/view.rs#L189-L197) 每次布局/重绘都全量调用 `prepare` | 鼠标悬停、拖选高亮、焦点切换等不改变场景的事件也会反复塑形全部可见文字并重建 `Path` | 在 `Local` 中按 `(scene.header, bounds.size, scale, scroll_transform)` 缓存准备好的原语与 `Lines`；仅在场景代次、尺寸或缩放变化时重新塑形 |
| **P-03** | **嵌套滚动全树重建 `LayoutIndex`**：[document.rs](../../crates/gpui-html-engine/src/document.rs#L155-L162) 每次 `scroll_nested` 成功后重跑 `LayoutIndex::new` | 在 `02-table`（200 行）或 `05-code`（1,500 行）的滚动容器内滚轮时，每步都遍历整棵 DOM 并重拼全文 | `LayoutIndex` 记录可滚祖先链与相对局部坐标，在 `extract()` 时叠加实时 `node.scroll_offset`，免去每次滚动重建整树索引 |

---

## 4. 交互手感与最小 DOM 能力补全

### 4.1 静态与通用阅读交互

| 编号 | 现状与代码锚点 | 待补能力 |
|---|---|---|
| **U-01** | **页内查找过于基础**：[text_extract.rs](../../crates/gpui-html-engine/src/blitz_adapter/text_extract.rs#L607-L616) 仅做区分大小写的单处 `str::find`；[session.rs](../../crates/gpui-html/src/session.rs#L942-L944) 在交互态直接返回 `NeedsBrowser` | 支持忽略大小写（默认开启）、全部匹配淡色高亮 + 当前匹配强调高亮、命中计数（如 `3 / 18`）、`Shift+Enter` 查上一处、以及通过 IPC 在交互态支持页内查找 |
| **U-02** | **鼠标阅读体验缺口**：[input.rs](../../crates/gpui-html/src/kit/input.rs) 仅支持单击、拖选和滚轮 | 补齐双击选词、三击选段、右键上下文菜单（复制 / 全选 / 复制链接地址 / 用完整浏览器打开）、悬停链接时向外发射 URL 预览事件，以及基础 `:hover`/`:active` 视觉反馈 |
| **U-03** | **嵌套滚动条不可拖动，且交互态禁用嵌套滚动**：[scroll.rs](../../crates/gpui-html/src/kit/scroll.rs) 只处理根视口滚动条；[input.rs](../../crates/gpui-html/src/kit/input.rs#L327-L331) 在 `is_interactive` 时跳过 `scroll_nested` | 暴露嵌套容器滚动条命中区支持拖动；在交互态通过 helper IPC 转发嵌套滚动或同步容器滚动偏移 |
| **U-04** | **纯 HTML 折叠控件 `<details>`/`<summary>`**：无静态折叠切换能力 | 在静态路径支持点击 `<summary>` 切换 `open` 属性并重排（无需启动 QuickJS） |

### 4.2 表单控件与脚本宿主（交互模式）

| 编号 | 现状与代码锚点 | 待补能力 |
|---|---|---|
| **I-01** | **输入框编辑能力不完整**：[editor.rs](../../crates/gpui-html/src/kit/editor.rs#L51-L160) 仅支持基础方向键与 `Ctrl+A/C/X`，`replace` 会删掉换行符，`NativeInput` 写死 `14px` 字号与 `4px` 左边距 | 补齐 `Ctrl+V` 粘贴、`Shift+方向键` 键盘框选、`Ctrl+方向键` 按词移动、鼠标点击/拖选定位光标；按节点样式应用真实字号与内边距；为 `<input type="password">` 掩码绘制圆点；为 `<textarea>` 保留多行换行与滚行 |
| **I-02** | **表单控件原生交互缺失**：[paint_sink.rs](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs#L1424-L1579) 已绘制 `checkbox`/`radio`/`select` 外观，但点击无原生状态切换 | 在交互态点击 `checkbox`/`radio` 时自动更新 `checked` 并按序派发 `input`/`change`；为 `<select>` 增加原生弹出选项列表并更新选中值 |
| **I-03** | **最小 DOM 与调度子集扩展**：[bridge.js](../../crates/gpui-html-script-host/src/bridge.js) 与 [dom_bridge.rs](../../crates/gpui-html-script-host/src/dom_bridge.rs#L123-L130) | 按需补齐 `setInterval`/`clearInterval`、`dataset`、`children`/`firstElementChild`/`nextElementSibling`/`closest`/`matches`/`insertBefore`/`replaceChildren`、`getBoundingClientRect`、事件坐标与修饰键（`ctrlKey`/`shiftKey`/`altKey`/`metaKey`）；为 `getElementById` 维护索引避免每次全树扫 `[id]` |

---

## 5. 对照 M0–M5 文档尚未完成的交付与验收项

以下事项直接决定组件能否从“功能可用原型”推进到“可切换产品默认预览后端（M5 通过）”：

### 5.1 基准验收与实机验证矩阵（硬门槛）

- [ ] **补跑 `fc406c4` 之后的正式 Windows 基准（`official_eligible = true`）**
  - 当前 [benchmark-report.md](../records/benchmark-report.md) 仅记录了 `fc406c4` 之前的 `--quick --runs 1`、125% DPI（2400×1350）快速测试结果，且 `git_commit` 为 `null`。
  - 须基于最新提交（并在有明确 Git commit 哈希的环境中）执行完整 **5 轮交错运行**（移除 `--quick`，`--runs 5`）：
    - 主测试：`1920×1080` 物理预览区、`100% DPI`；
    - 压力测试：`3840×2160` 物理预览区、`200% DPI`；
    - 10 轮开关回收曲线：核验第 6–10 轮相对第 2–5 轮私有提交中位数漂移 `≤ 16 MiB`；
    - 覆盖温存到期后（20–30 秒）稳定内存窗口与完整 100 次普通切换 / 60 次快切 / 60 秒图片滚动 / 20 轮交互循环。
- [ ] **补齐 [benchmark-report.md](../records/benchmark-report.md#4-功能验证与当前范围) 列出的未验证项**
  - 真实 Windows 中文输入法（微软拼音等）候选窗定位与预编辑跟随；
  - 跨显示器 DPI 迁移实测（`100% / 125% / 150% / 200% DPI × 80% / 100% / 125% 缩放`）；
  - 读屏器（Windows Narrator / NVDA）对 AccessKit 合成无障碍树的实操验证；
  - 与 Chromium / Edge 的逐像素或截图视觉回归对比基线（覆盖 6 页离线语料与典型 CSS 边界）；
  - 脱敏真实业务 / 智能体生成 HTML 语料独立回归（与合成语料分开统计）；
  - 多窗口并发压力测试。

### 5.2 架构设计与可观测性遗留项

- [ ] **冷存缩略图预览**：[tabs-and-budgets.md](../design/tabs-and-budgets.md#2-切换恢复与关闭顺序) 规划了 `320×180`（总预算 `2 MiB`）的非命中预览缩略图，目前冷切标签直接显示 `"正在排版…"` 空白占位。
- [ ] **分屏多可见面板（`max_visible_tabs > 1`）**：当前 [HtmlSession](../../crates/gpui-html/src/session.rs#L140-L145) 仅支持单一 `active: Option<TabId>` 与单一 `scene: Option<Arc<SceneSnapshot>>`，同窗口左右分屏同时显示两个预览页尚未支持。
- [ ] **分阶段耗时与池级精细预算接入**：
  - [HtmlStageTimingsMs](../../crates/gpui-html-protocol/src/metrics.rs#L106-L115)（`parse` / `style_layout` / `extract` / `upload` / `paint` / `first_visible` / `ready_for_input`）与主线程最长任务耗时尚未接入真实采集；
  - [budget.rs](../../crates/gpui-html/src/budget.rs#L57-L76) 中 `HtmlPoolMetrics` 的 `reserved_bytes`、`evictable_bytes` 仍为默认值 `0`，尚未补齐按 `Owner / Tab / Resource / Generation` 四元组追溯的详细记账。

### 5.3 业务宿主集成与安全回退（M0 / M5）

- [ ] **真实产品宿主接入与 A/E 组基线对照**：目前仍是独立工作区，尚无既有 Servo 路径与业务浏览器实现（A 组与 E 组为 `null`）；嵌入产品仓库后需按 [integration.md](../records/integration.md) 完成 `preview_backend`（`legacy` / `gpui-html`）配置开关、同机 A vs B/C 对照，以及按回退顺序实测无双订阅、无句柄/helper 泄漏。
- [ ] **切换默认后端前确认**：在静态功能、1080p/4K 内存门槛、10 轮回收与回退实测全部达标前，继续保持旧后端为默认值。

### 5.4 工程清理与对外分发前置项

- [ ] **移除已废弃的绘制中转依赖**：`fc406c4` 直连 Blitz-DOM 后，[crates/gpui-html-engine/src/lib.rs](../../crates/gpui-html-engine/src/lib.rs#L3-L4) 仍留有 `use anyrender as _; use blitz_paint as _;` 占位。建议清理 `blitz-paint` / `anyrender` 依赖，重跑 `python tools/notices.py` 更新 `THIRD_PARTY_NOTICES.md`，并同步更新 [dependencies.md](../records/dependencies.md) 与 [benchmark-report.md](../records/benchmark-report.md) 中仍描述旧 `blitz_paint::paint_scene` 全局锁的段落。
- [ ] **更新里程碑勾选状态**：[milestones.md](milestones.md) 中 M0–M5 的复选框目前全部未勾选，需按实际完成进度如实维护。
- [ ] **对外分发字体许可核查（发布阻断项）**：[dependencies.md](../records/dependencies.md#5-非代码资产许可证核对字体图片与测试样本) 指出 `blitz-dom-0.2.4/assets/moz-bullet-font.otf` 尚未确认独立分发许可；正式对外打包前必须向上游核实或采用替代方案。

---

## 6. 建议的分阶段执行计划

| 阶段 | 目标主题 | 覆盖条目 | 完成判据 |
|---|---|---|---|
| **P0：流畅度与现成缺陷修复** | 立刻提升滚动/交互手感并修已知 Bug | `P-01`、`P-02`、`P-03`、`R-05`、`R-10`、`R-12` | 视口内滚动 0 次 Worker 往返；`prepaint` 缓存命中时 0 次重复文本塑形；图片透明度、多行行内盒边框与字距选区均新增单测通过 |
| **P1：高频内容覆盖补齐** | 让真实 AI 报告与本地文档开箱即用 | `R-01`、`R-02`、`R-03`、`R-04`、`R-06`、`R-07` | 静态内联 `<svg>`、`data:` Base64 图片、WebP/GIF 首帧、本地相对 CSS、自然尺寸图片与 `background-image: url(...)` 全部有回归用例与限额校验 |
| **P2：阅读与交互精细化** | 贴近桌面浏览器阅读与表单体验 | `U-01`–`U-04`、`I-01`–`I-03`、`R-08`、`R-09`、`R-11` | 查找支持忽略大小写/全量高亮/计数/上下跳转；输入框支持粘贴、框选、掩码与多行；双击选词/右键菜单/嵌套滚动条可用；`transform` 命中与旋转准确 |
| **P3：正式验收与发布闭环** | 满足 M5 切换默认后端与分发条件 | 第 5 节全部条目 | 清理废弃依赖与文档；完成 5 轮 1080p/4K + 10 轮回收正式基准报告（`official_eligible=true`）；补齐 IME/DPI/读屏/视觉基线；解决字体许可；在宿主完成 A/B/C/D 对照与回退演练 |

---

## 7. 每阶段改动后的标准验证命令

```powershell
cargo fmt --all -- --check
cargo check --locked -p gpui-html --no-default-features
./tools/check-dependencies.ps1
cargo test --locked --workspace --all-features --no-fail-fast
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo build --release --locked -p html-gallery -p html-bench -p gpui-html-script-host --features html-gallery/script-client
./tools/gallery-smoke.ps1 -CheckIdle
./tools/gallery-smoke.ps1 -NoHelper
# 正式 5 轮验收基准（P3 阶段在符合条件的 1080p@100% 与 4K@200% 环境运行）
./target/release/html-bench.exe --scenario all --runs 5 --out target/win-official-bcd
```
