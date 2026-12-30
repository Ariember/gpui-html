# 项目目录与文件夹规范

> 返回：[文档中心](../README.md) · 上一步：[系统架构与依赖策略](system-architecture.md) · 下一步：[默认配置规范](configuration.md)

本文定义 `gpui-html` 独立 Rust 工作区的推荐目录树、各 Crate 内部模块边界、文件夹命名约定、测试语料与文档组织规范，以及嵌入已有宿主仓库时的路径映射规则。

---

## 1. 工作区总目录树规划

```text
gpui_html/
├── Cargo.toml                         # Workspace 清单（定义 members、default-members 与 workspace.dependencies）
├── Cargo.lock                         # 锁定的依赖树（提交入库，CI 使用 --locked 验证）
├── rust-toolchain.toml                # 固定 Rust 工具链（嵌入宿主时保留宿主工具链）
├── .cargo/
│   └── config.toml                    # Windows MSVC 构建、并行与目标配置（如有需要）
├── README.md                          # 项目简介、快速构建、六标签运行方式与回退说明（M5 交付）
├── THIRD_PARTY_NOTICES.md             # 第三方依赖、借鉴/移植代码（如 hui-rs）、字体与图片许可声明
├── crates/                            # 核心库与辅助进程（按依赖层级严格拆分）
│   ├── gpui-html-protocol/            # [L0] 纯值类型、版本号、绘制原语、IPC 协议、配置与错误定义
│   ├── gpui-html-engine/              # [L1] Blitz 适配、布局与场景提取、命中测试、文本行与录制后端
│   ├── gpui-html/                     # [L2] 宿主唯一组件入口：GPUI Kit 适配、Session、预算、静态 Worker、可选 IPC 客户端
│   └── gpui-html-script-host/         # [L2-opt] 独立可执行文件：QuickJS 运行时、DOM 绑定、计时器与受限 IPC 服务
├── examples/
│   └── html-gallery/                  # 独立 GPUI Kit 示例宿主（包名 html-gallery，含六标签与诊断面板）
├── tools/
│   └── html-bench/                    # Windows 基准工具（包名 html-bench：语料生成、采样、调度与报告导出）
├── fixtures/
│   └── html/                          # 离线测试语料、生成器种子、内容摘要清单与期望断言
└── docs/                              # 项目设计文档、目录规范与实测/调研记录
    ├── README.md                      # 文档总索引与按阶段阅读路线
    ├── overview/                      # 交付边界与一手查阅入口
    ├── architecture/                  # 系统架构、目录规范、默认配置
    ├── design/                        # 各子系统详细技术契约
    ├── verification/                  # Windows 验收基准、测试矩阵与 CI 命令契约
    ├── delivery/                      # M0–M5 里程碑清单与完成判据
    └── records/                       # 运行期/调研期活文档（宿主调研、依赖锁定、实测报告）
```

### Workspace `Cargo.toml` 规划原则

- `members` 涵盖：`crates/gpui-html-protocol`、`crates/gpui-html-engine`、`crates/gpui-html`、`crates/gpui-html-script-host`、`examples/html-gallery`、`tools/html-bench`。
- `default-members` 仅包含静态默认路径所需包（例如 `crates/gpui-html-protocol`、`crates/gpui-html-engine`、`crates/gpui-html`、`examples/html-gallery`、`tools/html-bench`），**不包含** `crates/gpui-html-script-host`，确保普通 `cargo build` / `cargo test` 不会隐式编译 QuickJS。
- 共享版本声明集中在 `[workspace.dependencies]`，避免工作区内出现重复版本的 `gpui`、`blitz-*` 或 `anyrender`。

---

## 2. 包职责与禁止依赖矩阵

| 包或目录 | 层级 | 主要职责 | 严禁依赖 |
|---|---|---|---|
| `crates/gpui-html-protocol` | L0 | 有版本的值类型（`Stamp`/`SceneHeader`）、资源键、输入事件、绘制命令、错误枚举、限额与配置、序列化协议 | GPUI、Blitz 文档、JS 指针或运行时句柄 |
| `crates/gpui-html-engine` | L1 | 文档封装、Blitz 适配层、样式、命中测试、文本片段、查找、场景提取与 `RecordingBackend` | GPUI、QuickJS、窗口系统（Winit 等） |
| `crates/gpui-html` | L2 | 面向宿主的唯一组件入口、Kit 适配、`HtmlSession`、多标签调度、内存预算、静态 Worker、可选 `script-client` IPC 客户端 | QuickJS（`rquickjs`/`rquickjs-sys`）、独立窗口运行时（`hui::App`）、Servo、WebView2 |
| `crates/gpui-html-script-host` | L2-opt | 独立可执行文件、QuickJS Runtime/Context、最小 DOM 绑定、计时器/微任务调度、受限 IPC 服务与 Windows Job/句柄清理 | GPUI、GPUI Kit、宿主内部命令总线 |
| `examples/html-gallery` | 示例 | 独立 GPUI Kit 示例宿主（包名 `html-gallery`），演示六标签、工具栏、缩放、主题切换、交互授权与诊断面板 | 产品私有服务、业务后端凭证 |
| `tools/html-bench` | 工具 | 离线测试语料生成、Windows 内存/CPU/GPU 采样、A–E 组编排、统计分位与 JSONL/CSV/Markdown 报告生成（包名 `html-bench`） | 非必要网络服务、宿主私有内部代码 |
| `fixtures/html` | 数据 | 6 类固定 HTML 语料、控制组、本地图片与字体样本、期望断言与内容摘要清单 | 真实用户数据、敏感信息、外网外链 |
| `docs/` | 文档 | 架构蓝图、设计契约、测试/验收规范、里程碑清单、宿主调研、依赖锁定、实测报告与第三方说明 | 未经核实或虚构的测试成绩 |

---

## 3. 各 Crate 内部文件夹与模块规范

### 3.1 `crates/gpui-html`（组件与宿主适配层）

```text
crates/gpui-html/
├── Cargo.toml                         # features: default = [], script-client = [...]
├── src/
│   ├── lib.rs                         # 公开 API 导出（HtmlView, HtmlSession, HtmlConfig, TabId, Events, Errors）
│   ├── config.rs                      # HtmlConfig 校验、默认值导出与动态更新策略
│   ├── services.rs                    # 宿主注入抽象（ResourceResolver, PermissionBroker, BrowserDelegate, Clock）
│   ├── session.rs                     # Entity<HtmlSession> 核心状态机、事件发射与异步取消
│   ├── tabs.rs                        # 多标签生命周期（Cold/Loading/Active/Warm/PausedScript/Closing）与恢复锚点
│   ├── budget.rs                      # 应用级多窗口字节预算管理器（Owner/Tab/Resource/Generation 记账与 trim）
│   ├── view.rs                        # HtmlView 轻量描述符（IntoElement + Styled）与工具状态绑定
│   ├── element.rs                     # 自定义 Element 三阶段（request_layout / prepaint / paint）与覆盖槽消费
│   ├── worker.rs                      # 可休眠固定静态文档线程、流式合并与任务版本校验
│   ├── transport.rs                   # 进程内通道抽象 + #[cfg(feature = "script-client")] helper 启动、IPC 客户端与看门狗
│   ├── diagnostics.rs                 # HtmlMetricsSnapshot、阶段计时与开发诊断面板数据
│   └── kit/                           # GPUI Kit 专属适配子目录（隔离 Kit 版本差异）
│       ├── mod.rs
│       ├── theme.rs                   # ActiveTheme -> HtmlTheme 快照与 --gpui-* 变量映射
│       ├── paint.rs                   # GpuiBackend：SceneSnapshot/DrawOp 重放与内容裁剪
│       ├── selection.rs               # Kit Base TextSelectionLayer/Handle/Run 适配与兼容层
│       ├── input.rs                   # 鼠标/键盘/IME 坐标逆变换、命中校验与焦点快捷键
│       ├── scroll.rs                  # 单权威滚动条同步与嵌套滚动冒泡
│       └── images.rs                  # 窗口级纹理缓存、跨窗口引用追踪与 Window::drop_image 释放
└── tests/                             # 组件级集成测试（无显示器逻辑、状态机、竞态与预算回归）
```

> **边界约束**：`kit/` 目录以外的模块（`session.rs`、`tabs.rs`、`budget.rs`、`worker.rs`、`transport.rs`）尽量避免直接耦合特定版本的 GPUI 绘制细节，以便在宿主升级或切换 Kit 分支时将改动收敛在 `kit/` 内。

### 3.2 `crates/gpui-html-protocol`（零 UI 依赖契约层）

```text
crates/gpui-html-protocol/
├── Cargo.toml
└── src/
    ├── lib.rs
    ├── stamp.rs                       # TabId, Stamp, SceneHeader, NodeKey（含代次与节点世代）
    ├── scene.rs                       # SceneSnapshot, ViewportMetrics, ScrollAnchor, 字节估算
    ├── draw.rs                        # DrawOp（PushClip/PopClip, Transform, FillRect, Border, Path, TextRun, Image）
    ├── text.rs                        # TextRun, FontFingerprint, UTF-8/字素簇/UTF-16 映射结构
    ├── hit.rs                         # HitRegion, SemanticKind, LinkTarget
    ├── resource.rs                    # ResourceId, ResourceSource（Inline/ProjectFile/Snapshot）, 尺寸档位
    ├── input.rs                       # 带 Stamp 的指针、键盘、滚动、查找与焦点消息
    ├── ipc.rs                         # 进程通信帧头（主次版本/会话/序号/类型/长度）、分片与背压确认消息
    ├── limits.rs                      # 输入大小上限、IPC 包上限、脚本预算常量默认值
    ├── error.rs                       # 统一错误枚举（ParseLimit, ResourceDenied, ScriptUnavailable, Busy 等）
    └── metrics.rs                     # HtmlMetricsSnapshot 与阶段耗时结构（支持 JSON 序列化）
```

### 3.3 `crates/gpui-html-engine`（排版与场景提取引擎）

```text
crates/gpui-html-engine/
├── Cargo.toml
├── src/
│   ├── lib.rs
│   ├── document.rs                    # !Send + !Sync 权威文档包装、输入限额前置校验、resolve 与状态查询
│   ├── style.rs                       # HtmlTheme 默认样式表注入、Document/Reader 模式样式拼装
│   ├── scene_builder.rs               # 视口 + 上下半屏预取裁剪、空间索引、SceneSnapshot 组装
│   ├── selection.rs                   # 文档序纯文本提取、空白折叠与预格式化区分、选区几何构建
│   ├── search.rs                      # 页内查找（Ctrl+F）匹配与定位
│   ├── recorder.rs                    # RecordingBackend（记录命令用于快照/结构断言测试，无窗口依赖）
│   └── blitz_adapter/                 # 隔离 Blitz 上游 API 变动的唯一边界
│       ├── mod.rs
│       ├── config.rs                  # DocumentConfig 构造与单调时钟单位适配
│       ├── resource_provider.rs       # 拒绝默认网络加载、接入受控 ResourceResolver
│       ├── paint_sink.rs              # 自定义 anyrender::PaintScene -> DrawOp（坐标还原与裁剪栈校验）
│       ├── text_extract.rs            # Parley/布局树文本行提取与重复文字防重开关
│       └── hit_test.rs                # 布局树逆变换命中测试与链接提取
└── tests/                             # 解析容错、布局断行断言、裁剪栈平衡、CJK/Emoji 选区测试
```

### 3.4 `crates/gpui-html-script-host`（独立 QuickJS 辅助进程）

```text
crates/gpui-html-script-host/
├── Cargo.toml                         # 唯一允许依赖 rquickjs 的 crate；[[bin]] name = "gpui-html-script-host"
├── src/
│   ├── main.rs                        # 进程入口：参数校验、环境清理、匿名管道/受控标准流握手、主循环
│   ├── runtime.rs                     # QuickJS Runtime/Context 初始化、memory_limit/stack_size/interrupt_handler
│   ├── dom_bridge.rs                  # 最小 DOM 子集桥接（节点键校验、查询、属性、classList、受控节点操作）
│   ├── events.rs                      # click/input/change/键盘/焦点冒泡、preventDefault 与监听器限额
│   ├── timers.rs                      # 微任务分批泵送、setTimeout/clearTimeout 与前台 30fps rAF 限流
│   ├── ipc_server.rs                  # 单在途场景许可、脏标记合并、资源按需请求与协议校验
│   ├── limits.rs                      # 执行超时（200ms/30ms）、微任务/定时器/监听器配额强校验
│   └── platform/
│       ├── mod.rs
│       └── windows.rs                 # Windows 句柄继承控制与进程所有权/清理适配
└── tests/                             # 死循环超时、递归爆栈、内存超限、异常退出、非法消息与最小 DOM 用例
```

### 3.5 示例、基准与离线测试语料目录规范

```text
examples/html-gallery/
├── Cargo.toml                         # features: script-client = ["gpui-html/script-client"]
└── src/
    ├── main.rs                        # 唯一负责独立模式 gpui_kit::init(cx) 与窗口启动
    ├── app.rs                         # 六标签工作台、--fixtures / --retain-all 等 CLI 参数解析
    ├── tabs_bar.rs                    # 标签切换、新建/关闭、温冷状态标识
    ├── toolbar.rs                     # 复制、缩放、查找、Document/Reader 切换、交互授权/停止、外部浏览器入口
    ├── diagnostics_panel.rs           # 实时展示 HtmlMetricsSnapshot 与预算占用
    └── fixture_loader.rs              # 加载 fixtures/html 清单与受控项目资源

tools/html-bench/
├── Cargo.toml
└── src/
    ├── main.rs                        # CLI（--scenario, --retain-all, --runs, --host, --out）
    ├── scenarios.rs                   # A–E 对照分组与 100 次切换 / 60 次快切 / 10 轮开关脚本编排
    ├── runner.rs                      # 启动 Release 宿主、同步就绪标记、控制测试流程
    ├── sampler/
    │   ├── mod.rs
    │   └── windows.rs                 # GetProcessMemoryInfo (PrivateUsage / WorkingSet)、CPU、GPU 与进程树去重
    ├── stats.rs                       # C0/Δ1/Δ6/峰值/中位数/最坏值/最近秩 P95 统计
    └── report.rs                      # 输出 JSONL 原始采样、CSV 汇总与 Markdown 报告

fixtures/html/
├── manifest.json                      # 固定随机种子、文件列表、SHA-256 内容摘要清单
├── 01-report/                         # 60 段中英文、标题、列表、10 锚点、链接
├── 02-table/                          # 200 行 × 8 列、数字、长列名、横向溢出
├── 03-layout/                         # 40 张卡片、Flex/Grid、CSS 变量、圆角、阴影、响应式断点
├── 04-images/                         # 6 张不同 1600×900 本地图（各重复 1 次）+ 1 张破图
├── 05-code/                           # 1,500 行代码、长行、中文注释、Emoji 与组合字素
├── 06-interactive/                    # 最小冒烟用例 index.html + 含文本框与定时器的基准页
├── controls/
│   ├── six-blank/                     # 控制组 1：六份空白页
│   └── six-identical/                 # 控制组 2：同一测试页六个实例（独立滚动位置）
└── expected/                          # 预期纯文本复制结果、结构断行断言与命中坐标清单
```

---

## 4. `docs/` 文档文件夹规范

### 目录分层与职责

| 子目录 | 存放内容 | 变更特性 |
|---|---|---|
| `docs/README.md` | 总导航、开发智能体总任务、按阶段阅读路线 | 新增/重命名文档时同步更新 |
| `docs/overview/` | 项目背景、能力边界、用户体验与外部查阅入口 | 相对稳定，范围变更时更新 |
| `docs/architecture/` | 系统架构、目录规范、依赖策略、默认配置 | 架构调整或 Crate 增减时更新 |
| `docs/design/` | 按子系统拆分的详细技术契约（组件/线程/渲染/脚本/安全/多标签/监控） | 随核心接口与契约演进同步维护 |
| `docs/verification/` | Windows 验收方案、测试矩阵、CI 命令与防回归要求 | 验收门槛或测试命令变化时更新 |
| `docs/delivery/` | M0–M5 分阶段里程碑清单与交付判据 | 按阶段勾选进度并记录偏差 |
| `docs/records/` | 调研、锁定依赖、第三方许可与真实基准测试报告 | **活文档**：仅填入真实采集/验证结果，禁止填占位假数据 |

### 文档编写与命名约定

1. **文件名规范**：统一使用小写 `kebab-case.md`（仅目录索引使用 `README.md`），禁止在文件名中使用空格、中文或版本号后缀。
2. **禁止信息漂移**：同一份默认参数、命令契约或验收门槛只在一个权威文档中完整定义，其他文档通过相对路径 Markdown 链接引用，不复制粘贴多份易过期的副本。
3. **相对链接要求**：`docs/` 内部一律使用相对链接（如 `../design/native-rendering.md`），确保离线阅读、Git 仓库和编辑器中均可直接跳转。
4. **严格区分设计与实测**：所有设计目标值、预算初值、状态机阈值留在 `architecture/`、`design/`、`verification/`；所有实际锁定的版本号、提交哈希、机器配置和跑分数据只写入 `docs/records/`。

---

## 5. 独立仓库与宿主集成路径映射

已有宿主工程允许按自身 Monorepo 习惯合并或调整顶层目录，但**必须保持第 2 节的 Crate 依赖方向、Feature 隔离与测试边界**。下表明确两种仓库形态的文档与目录对应关系：

| 逻辑资产 | 独立仓库模式（本仓库 `gpui_html`） | 宿主 Monorepo 嵌入模式（如 T3 Code） |
|---|---|---|
| 核心 Crate | `crates/gpui-html*` | `crates/gpui-html*`（或宿主既有 crates 目录） |
| 离线测试语料 | `fixtures/html/` | `fixtures/html/` |
| 宿主接入调研记录 | `docs/records/integration.md` | `docs/gpui-html/integration.md` |
| 依赖与许可证记录 | `docs/records/dependencies.md` | `docs/gpui-html/dependencies.md` |
| Windows 实测报告 | `docs/records/benchmark-report.md` | `docs/gpui-html/benchmark-report.md` |
| 设计与规范文档 | `docs/{overview,architecture,design,verification,delivery}/` | `docs/gpui-html/` 下按同结构归档 |

---

## 6. 代码与工程命名规范

- **Crate 与二进制名**：统一 `kebab-case`（`gpui-html`、`gpui-html-protocol`、`gpui-html-engine`、`gpui-html-script-host`、`html-gallery`、`html-bench`）。
- **Rust 模块与文件名**：统一 `snake_case.rs`；适配上游易变接口的模块集中放在子目录（如 `kit/`、`blitz_adapter/`、`platform/`）。
- **Feature 名**：使用 `kebab-case` 且语义直白（如 `script-client`），避免隐式启用重依赖的模糊 Feature 名（如 `full` / `all` 作为默认项）。
- **公开类型前缀**：跨 Crate 导出的主入口类型带明确域前缀（`HtmlSession`、`HtmlView`、`HtmlConfig`、`HtmlTheme`、`HtmlMetricsSnapshot`），避免与宿主或 GPUI 通用类型（如 `View`、`Session`、`Config`、`Theme`）冲突。
- **单测与集成测试归属**：纯算法/状态机单测放在模块内 `#[cfg(test)] mod tests`；跨模块契约测试（含假时钟、模拟 `ResourceResolver`、`RecordingBackend`）放在各 Crate 下的 `tests/` 目录。
