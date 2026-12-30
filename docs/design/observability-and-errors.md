# 监控指标与错误处理

> 返回：[文档中心](../README.md) · 上一步：[多标签生命周期与内存预算](tabs-and-budgets.md) · 相关验收：[Windows 六标签验收方案](../verification/windows-benchmark.md)

本文规定 `gpui-html` 的运行时指标快照（`HtmlMetricsSnapshot`）、采样频率、阶段耗时分解、结构化错误恢复策略以及线程/进程级故障边界。

---

## 1. 运行时指标与诊断面板

组件同时提供程序化只读快照 **`HtmlMetricsSnapshot`** 与开发模式诊断面板（在 `html-gallery` 及宿主调试视图中展示）：

- **按需采集、生产零累积**：详细采集器由宿主按需开启；默认生产路径仅维护常数级原子计数与当前状态，**禁止**把逐帧记录无限追加在内存中。
- **采样频率**：常规诊断每秒采样 1 次（`1000 ms`）；基准测试可提高至每 `250 ms` 一次。
- **诚实空值原则**：未采集到的指标必须填 **`null`** 并在报告中注明原因，**严禁填 `0` 假装通过**。

### `HtmlMetricsSnapshot` 字段样例

```json
{
  "scenario": "six-static",
  "phase": "settled",
  "run": 1,
  "sample_ms": 30000,
  "host_private_commit_bytes": null,
  "helper_private_commit_bytes": null,
  "private_working_set_bytes": null,
  "gpu_dedicated_bytes": null,
  "gpu_shared_bytes": null,
  "active_docs": 1,
  "warm_docs": 0,
  "cold_tabs": 5,
  "js_runtimes": 0,
  "pending_scenes": 0,
  "full_viewport_readbacks": 0,
  "decoded_live_bytes": null,
  "scene_live_bytes": null,
  "stale_replies_dropped": 0
}
```

### 结构化日志与阶段耗时口径

除快照计数外，诊断日志需携带（且遵守 [日志隐私脱敏规则](security-and-resources.md#6-安全边界诚实声明与日志脱敏)）：

- **上下文元数据**：构建版本、源内容摘要、工作区匿名 ID、当前 DPI、活动标签、后台任务数、资源引用、预留字节、失败类别、进程 ID（PID）与进程创建时间。
- **全链路阶段计时**：分别统计 `parse` / `style_layout` / `extract` / `upload` / `paint` / `first_visible` / `ready_for_input`。
- **分表汇报**：CPU 占用、GPU 显存（专用/共享）与帧率必须各自独立出表，严禁混合相加。

---

## 2. 错误分类、展示与恢复策略

| 错误枚举 | 用户可见展示与自动恢复策略 |
|---|---|
| `ParseLimit`、`ResourceLimit` | 明确说明触发的限额项、当前实际尺寸与可执行操作，保留查看源码入口 |
| `UnsupportedPaint`、`FontMismatch` | 标记受影响内容并按 [渲染能力表](native-rendering.md#3-首版渲染能力表) 局部降级，允许继续查看原页面 |
| `ResourceDenied`、`ScriptDenied` | 展示被拒绝的资源或能力类别，**不泄漏**本地绝对路径或敏感参数 |
| `EngineError`、`WorkerClosed` | 立即释放当前代次，独立重建受影响的静态文档；连续失败时降级至源码视图 |
| `ScriptUnavailable`、`ScriptTimeout`、`ScriptOom`、`ProtocolMismatch` | 回收/终止 helper 进程，向用户提示返回静态预览的具体原因及手动重试方式 |
| `Busy`、`StaleReply` | 有界背压（可重试）或静默丢弃过期结果，聚合计数，**严禁**触发通知风暴或反复重绘 |

---

## 3. 故障边界与崩溃约束

1. **宿主错误边界**：在组件与文档 Worker 线程边界设置宿主错误捕获与恢复机制，确保单页逻辑异常能够被隔离并上报 `EngineError` / `WorkerClosed`。
2. **诚实认知 Rust 边界**：Rust 的 `catch_unwind` / panic 捕获**无法处理**全部进程级故障——尤其是底层原生 C/C++ 库崩溃（如驱动或 C 绑定异常）以及操作系统进程级 OOM。因此**禁止**承诺组件对任意恶意输入“永不崩溃”。
3. **主线程卡顿定位**：凡可能阻塞 GPUI 主线程的工作（解析、解码、同步 IPC、大场景上传）必须通过实际调用栈定位并迁移至文档线程或异步解码任务，严禁留在 `request_layout` / `prepaint` / `paint` 热路径中。
