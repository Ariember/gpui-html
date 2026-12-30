# GPUI Kit 组件契约

> 返回：[文档中心](../README.md) · 上游架构：[系统架构与依赖策略](../architecture/system-architecture.md) · 关联设计：[文档线程、数据流与取消](threading-and-dataflow.md) · [Blitz 到 GPUI 原生绘制](native-rendering.md)

本文规定 `gpui-html` 面向宿主的公开接口语义、接入宿主窗口与标签系统的步骤，以及自定义 GPUI `Element` 在布局、绘制、主题、焦点、滚动与文本选择上的硬性约束。

---

## 1. 对外接口草案

以下 Rust 片段是要实现的本地 API 草案。实际开发时应把可编译的用法放入 `examples/html-gallery` 和文档测试中，**不要把草案中的类型当成第三方现成接口**。

```rust
use gpui_kit::*;
use gpui_html::{HtmlSession, HtmlView, TabId};

struct PreviewPane {
    session: Entity<HtmlSession>,
    active: TabId,
}

impl Render for PreviewPane {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().flex().flex_col().size_full().min_h_0().min_w_0()
            .child(
                HtmlView::new(self.active, self.session.clone())
                    .selectable(true)
                    .size_full()
            )
    }
}
```

### 所有权与窗口模型

- 实现 `HtmlView` 的 `IntoElement` 与锁定版本兼容的 `Styled`，保证上述尺寸链（`size_full().min_h_0().min_w_0()`）可用。
- `TabId` 是稳定、可复制的轻量标识值。
- 宿主创建一个 `Entity<HtmlSession>` 管理一个窗口内的多个预览页。
- **应用级预算管理器**协调多窗口全局配额；关闭一个窗口不得破坏其他窗口的内容与共享缓存引用。
- `render()` 内只创建轻量描述符（`HtmlView`）；文档、异步任务、滚动状态和焦点句柄都由持久实体持有。

### `HtmlSession` 核心方法约定

| 接口 | 行为约定 |
|---|---|
| `HtmlSession::new(config, services, cx)` | 创建空管理器，注入资源解析、授权、时间、日志与打开浏览器服务，延迟启动引擎 |
| `open(tab_id, source, options, cx)` | 注册来源和首版内容，默认静态。重复 ID 返回明确错误。未激活页只建描述符 |
| `activate(tab_id, cx)` | 切换前台、恢复视口和滚动锚点，变化时通知一次。重复激活幂等 |
| `update_source(tab_id, revision, source, cx)` | 接受递增版本，拒绝旧版，合并流式更新，旧脚本许可即刻失效 |
| `set_visible(tab_id, bool, cx)` | 由面板、窗口最小化和分屏可见性共同决定是否继续绘制 |
| `set_zoom(tab_id, ratio, cx)` | 限定 `0.5–3.0`，保存独立页面缩放，重新计算 CSS 视口 |
| `request_interactive(tab_id, grant, cx)` | 验证受信来源、版本、能力和进程配额，通过后启动辅助进程 |
| `return_to_static(tab_id, cx)` | 取消当前交互，销毁原环境，从静态源重建，标明临时 JS 状态会丢失 |
| `trim(level, cx)`、`close(tab_id, cx)` | 主动回收或关闭，幂等。关闭先使代次失效，异步释放完成后发事件 |
| `metrics()`、`subscribe` | 输出只读计数和状态事件。订阅遵循宿主 `EventEmitter` 与 `Subscription` 生命周期 |

### 来源、注入服务与事件契约

- **来源类型**：支持 `Inline(Arc<str>)`、`ProjectFile(ResourceKey)`、`Snapshot(ContentId)`，以受控项目根和内容哈希描述身份。
- **宿主注入服务**：宿主提供 `ResourceResolver`、`PermissionBroker`、`BrowserDelegate`；引擎不直接持有宿主对象。**严禁向脚本直接暴露以上服务。**
- **状态事件**：定义以下事件，且每项都必须携带标签标识（`TabId`）与版本信息（`Stamp`）：
  - `Ready`
  - `LinkRequested`
  - `TitleChanged`
  - `NeedsBrowser`
  - `ScriptStateChanged`
  - `SelectionChanged`
  - `ResourceDenied`
  - `Diagnostic`
  - `Released`

---

## 2. 宿主接入步骤

1. **保留宿主主循环与根组件**  
   保留应用现有的 `gpui_kit::init(cx)`、窗口、根组件和事件循环。只有独立示例（`html-gallery`）负责首次初始化。**不要**在组件内部调用 `hui::App::run` 或创建新窗口。
2. **接入现有标签注册表**  
   复用现有标签注册表，为 HTML 预览类型增加适配器，监听激活、关闭、文件变化、工作区切换和面板隐藏。使用标签稳定 ID，避免把数组下标当身份；关闭后重新使用同一 ID 也必须获得**新的代次（`generation`）**。
3. **实体生命周期与弱引用防泄漏**  
   新建面板时由宿主通过 `cx.new` 创建 Session，`open` 之后单独 `activate`；源变化走 `update_source`。切换窗口走重新绑定，事件回复需检查窗口身份。所有异步回调仅持有弱实体引用（`WeakEntity`），实体已释放时直接丢弃并归还资源配额。
4. **接入 Kit 交互控件与操作入口**  
   接入 Kit 的工具栏、菜单、轻提示、加载态和错误视图。标准操作包括：复制、缩放、还原、查找、刷新、交互预览和“用完整浏览器打开”。交互模式下必须显著显示来源、脚本运行状态及停止按钮。所有标签关闭行为与宿主保持一致。
5. **失败回退与防串帧规则**  
   静态页面加载失败时保留源码查看入口。只有**同一内容版本**才能暂用旧场景；切换到不同文档时先清空旧帧。冷存缩略图必须标记为预览态，在新布局到达前**禁止**对旧缩略图执行命中测试。

---

## 3. Element 三阶段、布局与主题规范

### 自定义 `Element` 生命周期约束

| 阶段 | 允许做的工作 | 验收要点 |
|---|---|---|
| `request_layout` | 声明尺寸、flex、最小宽高和外层样式 | 不解析 HTML，不启动 Worker，不用网页全文高度撑大面板 |
| `prepaint` | 读取实际边界、窗口缩放、可见裁剪和命中区域，登记选择几何 | 布局键变化才在允许的回调阶段发任务，避免在布局中反复更新实体 |
| `paint` | 使用当前不可变场景绘制背景、路径、文字、图片、选择和焦点 | 不做 I/O、JS、阻塞等待、同步解码或逐帧 DOM 遍历 |
| 输入与异步完成 | 复用窗口命中与事件传播，验证版本后更新可见实体 | 仅在可见变化时触发 `cx.notify()`，静止页无周期性刷新 |

### 主题与阅读模式

- 使用 `gpui_kit::component::ActiveTheme` 读取 `cx.theme()`，建立 `HtmlTheme` 快照，映射背景、正文、弱文本、边框、链接、选择、焦点和等宽字体到低优先级默认样式及 `--gpui-*` CSS 变量。
- 颜色变更可触发重绘；字号、字体与字距等影响排版的属性必须进入布局缓存键。**主题变化不得执行脚本。**
- 模式区分：
  - `Document` 模式：保留作者样式，补齐缺省值。
  - `Reader` 模式：在用户主动选择后使用宿主排版与配色。
  - 工具栏始终跟随宿主 Kit 主题。明暗切换、缩放、面板拖动与分屏时，不允许旧场景覆盖新主题。

### 裁剪、弹窗遮罩与焦点快捷键

- **裁剪同步**：预览边界使用 GPUI 的内容裁剪机制约束；圆角、滚动与嵌套裁剪必须同步命中区域。当 Kit 的弹窗、菜单与遮罩打开时，网页绝不能穿透接收指针或键盘输入。
- **焦点与快捷键**：预览拥有独立的 `FocusHandle` 和按键上下文，通过 `track_focus` 接入焦点树。仅在预览获取焦点时处理 `Ctrl+C`、`Ctrl+A`、`Ctrl+F`、`Ctrl++/-` 和 `Ctrl+0`。`Esc` 先退出当前查找或选择，未消费的事件交还宿主。输入框编辑和 IME 组合期间禁止截走编辑快捷键。

### 单一权威滚动源

- 滚动只设一个权威来源：外层使用 Kit 滚动条时将偏移同步到文档，不再给视口套第二个独立滚动容器。
- 嵌套滚动优先交给当前可滚动区域，到达边界后才向外传递。
- 必须完整测试触控板、鼠标滚轮、键盘翻页与拖动滚动条。

### 文本选择适配

- 优先复用 Kit Base 的 `TextSelectionLayer`、`TextSelectionHandle`、`TextSelectionRun`（参见 [查阅入口 [2–5]](../overview/references.md#1-15-查阅清单)）。
- 接入前先检查宿主根组件是否已安装选择层，确保**每个窗口仅有一份**。
- 每个可选择区域拥有稳定身份，注册当前行的几何与文本范围。
- 若宿主锁定的是旧版 Kit 且缺少该适配点，在 `crates/gpui-html/src/kit/selection.rs` 实现兼容层，提供跨行复制与正确的焦点范围。
