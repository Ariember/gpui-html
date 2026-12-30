# gpui-html 文档中心

**面向 Rust + GPUI Kit 的多标签 HTML 预览组件**  
设计版本 1.0 · 2026-12-30 · Windows x64 优先 · 交付对象为负责修改代码、运行测试的开发智能体与维护工程师

---

## 直接给开发智能体的总任务

> 在当前 Rust 工作区实现 `gpui-html`。用 Blitz 解析 HTML、计算样式和排版，借鉴 hui-rs 的绘制实现，把当前视口画进宿主已有的 GPUI Kit 窗口。默认静态浏览，不启动 QuickJS、Servo 或 WebView2。用户明确启用受信交互预览时，按需启动独立的 QuickJS 辅助进程。保留宿主现有浏览器，供需要完整网页能力的任务按需使用。
>
> 先检查仓库、依赖和旧渲染路径，采集现状，随后按 [交付里程碑](delivery/milestones.md) 逐阶段修改、编译、测试。直接在工作区交付可用代码、示例、基准工具和测试报告。不要只回复方案，不要创建第二套应用主循环。保留与本任务无关的已有改动。某个阶段受平台限制时，继续完成可独立验证的部分，标明未验证项及复现命令。
>
> 目标是让六个 HTML 标签可以随时切换，同时只为当前可见的内容支付高清绘制成本。以 [Windows 六标签验收方案](verification/windows-benchmark.md) 的实测结果决定是否替换默认预览路径。禁止把示例数字或约 1 GB 的历史观察值写成测试结果。

---

## 快速导航

| 主题 | 文档 | 涵盖范围 |
|---|---|---|
| **总览与边界** | [交付边界与落地前检查](overview/scope-and-boundaries.md) | 宿主背景、用户体验矩阵、能力分级、代码落地前 5 项基线检查 |
| | [查阅入口](overview/references.md) | GPUI Kit、Blitz、hui-rs、rquickjs、Windows API、Servo/WebView2 一手资料（[1]–[15]） |
| **架构与规范** | [系统架构与依赖策略](architecture/system-architecture.md) | 一份布局引擎 + 两条执行路径、Crate 依赖 DAG、依赖选型与 Feature 隔离 |
| | [项目目录与文件夹规范](architecture/directory-structure.md) | 工作区目录树、各 Crate 内部模块规范、Fixture 与 Docs 规范、独立/宿主仓库映射 |
| | [默认配置规范](architecture/configuration.md) | `HtmlConfig` 默认 TOML、参数校验与单一事实来源规则 |
| **详细设计** | [GPUI Kit 组件契约](design/gpui-kit-contract.md) | `HtmlView`/`HtmlSession` API 草案、宿主接入步骤、Element 三阶段、主题/焦点/滚动/选区 |
| | [文档线程、数据流与取消](design/threading-and-dataflow.md) | `!Send + !Sync` 唯一所有者模型、`Stamp`/`SceneHeader`、可靠队列与覆盖槽、流式合并 |
| | [Blitz 到 GPUI 原生绘制](design/native-rendering.md) | 渲染最短路径、`SceneSnapshot`/`DrawOp`、坐标与缩放公式、首版 CSS 能力表、文本与图像复用 |
| | [QuickJS 按需加载与交互](design/quickjs-interactive.md) | 独立 helper 状态机、匿名管道 IPC、最小 DOM 子集、运行预算与故障控制 |
| | [来源、资源与能力控制](design/security-and-resources.md) | 未受信策略、`ResourceResolver`、路径隔离、外链控制、过大输入限制与降级边界 |
| | [多标签生命周期与内存预算](design/tabs-and-budgets.md) | 一热一温冷存状态机、切换/恢复/回收策略、预算表核算、常见失控点排查 |
| | [监控指标与错误处理](design/observability-and-errors.md) | `HtmlMetricsSnapshot` 指标口径、阶段耗时、错误枚举恢复策略与错误边界 |
| **验证与交付** | [Windows 六标签验收方案](verification/windows-benchmark.md) | 6 页固定语料与 06 冒烟样例、`PrivateUsage` 采样公式、A–E 对照分组、首轮通过门槛 |
| | [测试矩阵、命令与 CI](verification/testing-and-ci.md) | 8 类测试矩阵、交付命令契约、依赖图防回归校验 |
| | [分阶段实现与交付清单](delivery/milestones.md) | M0–M5 里程碑清单、回退约束、给执行智能体的完成判据 |
| | [优化路线与未完成项清单](delivery/optimization-and-gaps.md) | 基于 `fc406c4` 的渲染/性能/交互短板盘点、M0–M5 遗留项与 P0–P3 推进计划 |
| **活文档记录** | [实测与锁定记录目录](records/README.md) | [宿主接入调研](records/integration.md) · [依赖与许可清单](records/dependencies.md) · [Windows 实测报告](records/benchmark-report.md) |

---

## 按角色与阶段的阅读路线

1. **首次接入或启动 M0（调研基线）**  
   [交付边界与落地前检查](overview/scope-and-boundaries.md) → [系统架构与依赖策略](architecture/system-architecture.md) → [项目目录与文件夹规范](architecture/directory-structure.md) → 填写 [宿主接入调研](records/integration.md) 与 [依赖与许可清单](records/dependencies.md)。
2. **实现 M1–M2（静态渲染与 Kit 组件）**  
   [GPUI Kit 组件契约](design/gpui-kit-contract.md) → [文档线程、数据流与取消](design/threading-and-dataflow.md) → [Blitz 到 GPUI 原生绘制](design/native-rendering.md) → [来源、资源与能力控制](design/security-and-resources.md)。
3. **实现 M3（多标签预算与回收）**  
   [默认配置规范](architecture/configuration.md) → [多标签生命周期与内存预算](design/tabs-and-budgets.md) → [监控指标与错误处理](design/observability-and-errors.md)。
4. **实现 M4（按需 QuickJS 交互）**  
   [QuickJS 按需加载与交互](design/quickjs-interactive.md) → [来源、资源与能力控制](design/security-and-resources.md) → [测试矩阵、命令与 CI](verification/testing-and-ci.md)。
5. **执行 M5（Windows 验收、回归与切换）**  
   [Windows 六标签验收方案](verification/windows-benchmark.md) → [测试矩阵、命令与 CI](verification/testing-and-ci.md) → [分阶段实现与交付清单](delivery/milestones.md) → 填写 [Windows 实测报告](records/benchmark-report.md)。

---

## 文档维护约定

- **设计规格（`overview/`、`architecture/`、`design/`、`verification/`、`delivery/`）** 描述目标契约、默认值与验收标准；其中出现的数字、状态机和阈值属于工程设计目标，不得当作已测结果。
- **活文档记录（`records/`）** 存放依赖锁定版本、宿主调研结果、第三方许可证与真实机器的基准报告；未完成采集的字段必须写 `null` 或 `待测`，禁止虚填。
- 源文档拆分自《gpui-html 开发文档》（设计版本 1.0，2026-12-30），全量保留所有技术约束、示例契约与验收口径。
