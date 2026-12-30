# 一手查阅入口

> 返回：[文档中心](../README.md) · 依赖记录：[依赖与许可清单](../records/dependencies.md)

以下资料用于查证第三方库与操作系统接口行为。执行时必须对照工作区锁文件锁定版本，并在 [宿主接入调研](../records/integration.md) 与 [依赖与许可清单](../records/dependencies.md) 中补齐实际版本号与提交号。

本项目文档中的状态机、消息协议、限额、默认配置与性能门槛属于项目自身设计，不来自以下第三方文档。

---

## 1–15 查阅清单

| 编号 | 领域 | 一手资料 | 查阅重点 |
|---|---|---|---|
| [1] | GPUI Kit | [GPUI Kit 入门](https://gpui-kit.com/docs/getting-started/) | 初始化、应用根、窗口、实体 |
| [2] | GPUI Kit | [GPUI Kit 绘制](https://gpui-kit.com/docs/paint/) | 自定义 Element 三阶段、裁剪及命中 |
| [3] | GPUI Kit | [GPUI Kit 主题](https://gpui-kit.com/component/theme/) · [焦点指南](https://gpui-kit.com/docs/focus/) | 主题读取、焦点转移与快捷键范围 |
| [4] | GPUI Kit | [GPUI Base 文本选择](https://gpui-kit.com/base/text-selection/) | 跨片段选择、作用域与窗口生命周期 |
| [5] | GPUI / Kit | [GPUI Window](https://docs.rs/gpui/latest/gpui/struct.Window.html#method.drop_image) · [Kit 原生扩展](https://gpui-kit.com/docs/native-extension/) | 图集移除、宿主集成边界。Kit 分支以本地接口为准 |
| [6] | Blitz | [DioxusLabs/Blitz](https://github.com/DioxusLabs/blitz) | 模块划分、已知限制、示例 |
| [7] | Blitz | [HtmlDocument](https://docs.rs/blitz-html/latest/blitz_html/struct.HtmlDocument.html) · [BaseDocument](https://docs.rs/blitz-dom/latest/blitz_dom/struct.BaseDocument.html) · [DocumentConfig](https://docs.rs/blitz-dom/latest/blitz_dom/struct.DocumentConfig.html) | 所有权、解析、布局、命中和资源接口 |
| [8] | Blitz / anyrender | [paint_scene](https://docs.rs/blitz-paint/latest/blitz_paint/fn.paint_scene.html) · [PaintScene](https://docs.rs/anyrender/latest/anyrender/trait.PaintScene.html) | 布局前置要求和绘制命令 |
| [9] | hui-rs | [tcper/hui](https://github.com/tcper/hui) | `src/render.rs`、`src/dom.rs`、`src/geometry.rs` 与平台层，Windows 支持进度 |
| [10] | hui-rs | [hui-rs 文档](https://docs.rs/hui-rs/latest/hui/) · [入口源码](https://docs.rs/hui-rs/latest/src/hui/lib.rs.html) | `App::run` 自有窗口和事件循环、CSS 与 JS 实现范围 |
| [11] | QuickJS | [rquickjs Runtime](https://docs.rs/rquickjs/latest/rquickjs/struct.Runtime.html) · [QuickJS 手册](https://bellard.org/quickjs/quickjs.html) | 中断、分配器、栈与生命周期，具体 API 以绑定版本为准 |
| [12] | Windows 内存 | [Windows 私有提交内存](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex) · [扩展计数器](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex2) | `PrivateUsage` 与 `PrivateWorkingSetSize`，旧系统探测支持后降级 |
| [13] | Windows 进程 | [Windows Job Object 限制](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information) | 对辅助进程的退出清理及句柄所有权 |
| [14] | 浏览器对照 | [Servo 绘制层](https://doc.servo.org/src/paint/paint.rs.html) · [WebView](https://doc.servo.org/servo/struct.WebView.html) · [WebView2 进程模型](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model) | 旧实现对照、共享上下文、测量范围 |
| [15] | 浏览器安全 | [WebView2 内容安全](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/security) | 浏览器回退涉及的来源和宿主能力检查 |

---

## 按引用文档速查

- **组件与绘制相关（[1]–[5]）**：见 [系统架构与依赖策略](../architecture/system-architecture.md)、[GPUI Kit 组件契约](../design/gpui-kit-contract.md)、[Blitz 到 GPUI 原生绘制](../design/native-rendering.md)。
- **排版引擎与参考实现（[6]–[10]）**：见 [系统架构与依赖策略](../architecture/system-architecture.md)、[Blitz 到 GPUI 原生绘制](../design/native-rendering.md)。
- **QuickJS 运行时与限额（[11]）**：见 [QuickJS 按需加载与交互](../design/quickjs-interactive.md)。
- **Windows 内存采样、进程清理与旧路径对照（[12]–[15]）**：见 [QuickJS 按需加载与交互](../design/quickjs-interactive.md)、[Windows 六标签验收方案](../verification/windows-benchmark.md)。
