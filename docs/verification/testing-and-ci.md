# 测试矩阵、命令与持续集成

> 返回：[文档中心](../README.md) · 验收方案：[Windows 六标签验收方案](windows-benchmark.md) · 交付清单：[分阶段实现与交付清单](../delivery/milestones.md)

本文汇总 `gpui-html` 必须覆盖的 8 类功能与稳定性测试矩阵、交付后的标准构建/测试/基准命令契约，以及 CI 依赖树防回归校验要求。

---

## 1. 测试矩阵

| 测试分组 | 核心用例 | 必须断言 |
|---|---|---|
| **解析和场景** | 缺闭合标签、空文档、内联样式、外部样式被拒、超大表格 | 无崩溃，场景 `PushClip`/`PopClip` 栈严格平衡，NaN/负尺寸等无效几何不进入绘制 |
| **文字和输入** | CJK、双向文字（BiDi）、组合字素、Emoji、IME 预编辑、跨行拖选 | 无 UTF-8/UTF-16 越界偏移，纯文本复制逐字正确，选区随滚动实时更新 |
| **主题和视觉** | 明暗主题切换、Document/Reader 模式、DPI × 缩放组合、宿主弹窗遮挡 | 无双重缩放、无主题串页、菜单不穿透、文字不错行或重复绘制 |
| **标签竞态** | 关闭再开同 ID、旧图片晚到、切页瞬间滚动、关闭窗口、后台收到大场景 | 旧 `Stamp`/代次消息永不命中新代次，旧订阅与纹理/字节资源彻底释放 |
| **静态隔离** | 含 `<script>`、内联事件属性、自动跳转、受拒外链/本地文件、整页导入 | 零 helper 进程创建，无任何未经授权的网络与工作区外文件访问 |
| **脚本生命周期** | helper 缺失、执行超时、堆内存超限、协议不匹配、子进程崩溃、撤权 | 宿主主窗口始终保持响应，正确回退静态预览，子进程与计时器归零 |
| **内存回归** | 解码并发上限、慢 UI 消费者、大图重复引用、100 次切页、10 轮开关 | 有界队列与覆盖槽生效，共享资源不重复持有，全视口像素回传帧数为 `0` |
| **可访问性** | 键盘导航、链接可读名称、焦点可见指示、图片替代文本、文本缩放 | 按锁定 Kit 版本接入可用语义通道，缺失能力明确记录并保留键盘/文本入口 |

### 测试实现纪律

- **无窗口单元测试**：使用假时钟、模拟 `ResourceResolver` 与无窗口 `RecordingBackend` 执行确定性断言。
- **视觉与结构基准**：视觉对比必须固定测试平台与字体集，外部浏览器截图仅作人工参考。对布局坐标与断行做**结构断言**，像素级差异对比需单独标记抗锯齿区域，**禁止通过放宽整图误差阈值掩盖缺字、重叠或错位**。
- **CI vs 真机分工**：CI 必须覆盖纯静态、带 `script-client` 交互、Windows MSVC 构建以及无显示器单测/集成测试；真实窗口绘制、IME 组合输入、跨屏 DPI 迁移与 GPU 显存占用须在带桌面的 Windows 机器上实测验证。

---

### Gallery 静态首屏对照

按下节第 6 步构建 Release 后，在有桌面的 Windows 环境运行 `./tools/gallery-visual.ps1`。本机需有 Python、Pillow、NumPy、Playwright 和配套的离线 Chromium。输出目录含各页的 `gallery.png`、`chromium.png` 和汇总文件 `summary.json`。对比两轮时，先核对语料清单、各页 HTML 和 Chromium 截图的哈希、视口尺寸与缩放。

以下为浅色文档在 1920 × 1080 CSS 像素、125% 缩放、Chromium 153.0.8010.12 下的本机记录。每页统计整张 2400 × 1350 截图所有 RGB 通道的平均绝对误差，取值范围为 0 至 255。六页均值由 8.59 降至 2.66，独立 CSS 样例另计。

| 页面 | 调整前 | 调整后 |
|---|---:|---:|
| 01 报告 | 12.44 | 3.69 |
| 02 表格 | 12.97 | 2.94 |
| 03 布局 | 10.01 | 3.08 |
| 04 图片 | 2.88 | 1.62 |
| 05 代码 | 8.52 | 3.54 |
| 06 交互页的静态入口 | 4.72 | 1.09 |
| CSS 样例 | 0.60 | 0.54 |

定位抗锯齿差异时，另取两张图中任一张 3 × 3 邻域灰度极差大于 16 的像素作为边缘候选。六页中，边缘区外任一通道差值大于 16 的像素最多占整图的 0.284%。边缘区也可能包含字形错位，表中误差保留全部像素。截图仅用于定位差异，滚动后的命中、表格行高、文字断行与吸顶位置由引擎测试单独核对。

---

## 2. 交付命令契约

以下为实现完成后必须可运行的命令契约（新包与 CLI 参数由开发实现者创建）。所有执行均须基于工作区锁定依赖（`--locked`）；嵌入已有宿主时，针对已有包名提供等效命令；对仓库中原本即无法编译的无关部分须单列原始错误。

```powershell
# 1. 代码格式检查
cargo fmt --all -- --check

# 2. 纯静态路径编译与依赖树核查
cargo check --locked -p gpui-html --no-default-features
cargo tree --locked -e features -p gpui-html

# 3. 核心静态包测试
cargo test --locked -p gpui-html-protocol -p gpui-html-engine -p gpui-html

# 4. 可选脚本客户端与独立 helper 测试
cargo test --locked -p gpui-html --features script-client
cargo test --locked -p gpui-html-script-host

# 5. 全目标全特性静态检查（零警告）
cargo clippy --locked -p gpui-html -p gpui-html-engine -p gpui-html-protocol -p gpui-html-script-host --all-targets --all-features -- -D warnings

# 6. Release 构建 helper 与独立示例宿主
cargo build --locked --release -p gpui-html-script-host -p html-gallery --features html-gallery/script-client

# 7. 启动独立六标签示例宿主
cargo run --locked --release -p html-gallery --features script-client -- --fixtures fixtures/html

# 8. 运行 Windows 基准（C 组日常 / B 组全常驻 / D 组交互循环）
cargo run --locked --release -p html-bench -- --scenario six-static --runs 5 --out target/html-report
cargo run --locked --release -p html-bench -- --scenario six-static --retain-all --runs 5 --out target/html-retain-all
cargo run --locked --release -p html-bench -- --scenario interactive-cycle --runs 5 --out target/html-interactive
```

---

## 3. `html-bench` 与 CI 防回归红线

1. **真实进程驱动**：`html-bench` 必须拉起真实的 Release 宿主进程并与其交换就绪与采样标记，支持通过 `--host <path>` 指定业务宿主，默认从 Cargo 元数据解析 `html-gallery` 可执行文件位置。
2. **无 helper 独立静态运行**：基准工具与宿主必须能够在**不存在 `gpui-html-script-host.exe` 的目录**中完整通过静态场景用例。
3. **依赖图红线门禁**：CI 必须同时审计 `gpui-html` 的默认构建（`--no-default-features`）与 `--features script-client` 构建的依赖树，断言两者均**不包含** `rquickjs`、`rquickjs-sys`、Servo 或 WebView2 运行依赖。
4. **已有浏览器的宿主**：若业务宿主本身已经依赖 Servo/WebView2 作为完整浏览器入口，CI 需单独核验 `gpui-html` 组件自身依赖树洁净，并通过运行时测试验证宿主浏览器在静态预览中保持延迟创建（零初始化）。
5. **结果报告产出**：基准输出按 [Windows 实测报告模板](../records/benchmark-report.md) 汇总，包含 A–D 组核心指标、单位、监控范围、失败次数、语料摘要与机器配置。
