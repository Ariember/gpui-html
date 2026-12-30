# 默认配置规范（HtmlConfig）

> 返回：[文档中心](../README.md) · 上一步：[项目目录与文件夹规范](directory-structure.md) · 相关设计：[多标签生命周期与内存预算](../design/tabs-and-budgets.md) · [QuickJS 按需加载与交互](../design/quickjs-interactive.md)

## 1. 配置定位与单一事实来源

将所有运行参数集中到带有默认值、显式单位与范围校验的 `HtmlConfig` 结构体中（定义在 `gpui-html-protocol` 或 `gpui-html` 配置模块，供协议层、引擎层与宿主共享）。

- **宿主集成原则**：已有宿主设置系统时实现字段映射即可，无需强制增加一份独立配置文件。
- **权限边界**：单个 HTML 页面无权改写全局预算、缓存限额或信任策略。
- **单一事实来源**：业务代码从一个 `Default` 定义导出文档样例与测试断言，避免代码、文档和测试用例之间多份常量漂移。

---

## 2. 建议默认配置（TOML 格式）

以下为项目自定义 TOML 格式，所有默认值均为设计初值，可随有记录的 Windows 实测结果调整。

```toml
[html]
mode = "static"
max_visible_tabs = 1
max_warm_tabs = 1
warm_ttl_ms = 15000
stream_coalesce_ms = 100
max_pending_scenes_per_panel = 1

[html.cache]
source_mib = 8
scene_mib = 8
images_mib = 24
scratch_mib = 8
thumbnails_mib = 2
gpu_mib = 32

[html.javascript]
activation = "explicit_trusted_revision"
max_sessions = 1
runtime_mib = 24
stack_kib = 512
paused_ttl_ms = 30000
handshake_timeout_ms = 3000
shutdown_timeout_ms = 1000

[html.resources]
remote = "deny"
project_files = "granted_only"
max_parallel_decodes = 2
```

---

## 3. 字段语义与校验规则

| 配置段 | 字段 | 默认值 | 单位 / 语义 | 校验与特殊值 |
|---|---|---:|---|---|
| `[html]` | `mode` | `"static"` | 默认预览模式 | 静态优先，不隐式开启交互 |
| | `max_visible_tabs` | `1` | 同时可见面板数 | 必须 `>= 1`；分屏场景由宿主显式调高 |
| | `max_warm_tabs` | `1` | 最大温存标签数 | 允许 `0`（显式禁用温存），拒绝负数/溢出 |
| | `warm_ttl_ms` | `15000` | 温存到期毫秒数 | 拒绝负数和无意代表无限的 `0` |
| | `stream_coalesce_ms` | `100` | 流式更新合并窗口（ms） | 必须 `> 0` |
| | `max_pending_scenes_per_panel` | `1` | 每面板待消费场景上限 | 必须为正有界值，默认 1（覆盖槽） |
| `[html.cache]` | `source_mib` | `8` | 源内容与未合并更新软预算（MiB） | 1 MiB = 1,048,576 字节，必须 `> 0` |
| | `scene_mib` | `8` | 当前 + 待显示场景软预算（MiB） | 每份约 4 MiB，必须 `> 0` |
| | `images_mib` | `24` | CPU 解码图片 LRU 软预算（MiB） | 必须 `> 0` |
| | `scratch_mib` | `8` | 临时解码与局部栅格预算（MiB） | 必须 `> 0` |
| | `thumbnails_mib` | `2` | 冷存缩略图软预算（MiB） | 允许按需关闭或设下界，拒绝溢出 |
| | `gpu_mib` | `32` | 组件独占 GPU 纹理预算（MiB） | 按窗口独立记账，不与 CPU 表相加 |
| `[html.javascript]` | `activation` | `"explicit_trusted_revision"` | 脚本启用策略 | 必须绑定受信来源与内容版本 |
| | `max_sessions` | `1` | 并发交互会话上限 | 必须 `>= 1`（禁用脚本请通过编译开关或策略拒绝） |
| | `runtime_mib` | `24` | QuickJS 堆上限（MiB） | 创建 Runtime 后、Context 前设置 |
| | `stack_kib` | `512` | QuickJS 最大栈（KiB） | 必须 `> 0` |
| | `paused_ttl_ms` | `30000` | 隐藏后暂停宽限期（ms） | 停止/撤权/换源不受宽限期延迟 |
| | `handshake_timeout_ms` | `3000` | helper 启动握手超时（ms） | 必须 `> 0` |
| | `shutdown_timeout_ms` | `1000` | helper 退出宽限超时（ms） | 超时后终止子进程句柄 |
| `[html.resources]` | `remote` | `"deny"` | 远程子资源策略 | 默认拒绝全部远程请求 |
| | `project_files` | `"granted_only"` | 项目文件访问策略 | 仅允许显式授权的项目根内资源 |
| | `max_parallel_decodes` | `2` | 最大并发图片解码数 | 必须 `>= 1` |

---

## 4. 运行时动态变更行为

1. **严格拒绝非法值**：拒绝负数、算术溢出以及无意代表“无限制”的零值（仅 `max_warm_tabs = 0` 等明确语义的开关允许为 0）。
2. **局部失效**：配置变化只使直接受影响的缓存失效，不无故重建无关标签。
3. **下调预算即时回收**：运行时下调任一缓存或标签上限必须立即触发对应层级的 `trim` 回收流程（详见 [内存紧张处理顺序](../design/tabs-and-budgets.md#3-内存紧张时的回收顺序)）。
4. **收紧权限立即撤权**：将远程资源、项目文件或脚本策略收紧时，必须**立即**撤销不再符合条件的资源许可与活动脚本会话，禁止拖延到下次切换或等待暂停超时。
