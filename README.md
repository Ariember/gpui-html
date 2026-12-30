# gpui-html

在已有的 GPUI Kit 窗口里预览 HTML 报告、表格、图片和代码。Blitz 在文档线程解析、排版，`HtmlView` 将当前视口的文字、图形和图片绘制到宿主窗口。默认静态预览，页面脚本不会执行。可选的交互模式在独立 QuickJS 进程中运行受信版本的内联脚本。

本仓库是独立 Rust 工作区，提供 [六标签示例](examples/html-gallery/src/main.rs)、[离线语料](fixtures/html/manifest.json) 和 [Windows 基准工具](tools/html-bench/src/main.rs)。现有产品的浏览器与预览后端切换由宿主接入。

## 启动示例

如果使用本地 Windows x64 压缩包，先完整解压，在解压出的 `gpui-html` 文件夹中启动 `html-gallery.exe`。保留同目录的 `fixtures` 和 `gpui-html-script-host.exe`。第 06 页默认静态，只有确认来源可信后才启用交互。包内的 `licenses` 收录依赖发布包提供的许可文本。对外分发前请核对[内嵌字体说明](docs/records/dependencies.md)。

在 Windows x64 桌面环境安装 rustup、Visual Studio C++ 桌面开发工具和 Windows SDK，使用 MSVC 工具链。在仓库根目录打开 PowerShell。Rust 版本由 [rust-toolchain.toml](rust-toolchain.toml) 固定，首次构建需要下载依赖。

**静态预览**只需运行以下命令，运行目录可以没有脚本辅助进程。

```powershell
cargo run --locked --release -p html-gallery -- --fixtures fixtures/html
```

**受信交互预览**需要同时构建带 `script-client` 的宿主和辅助进程。发布时将同一版本的 `gpui-html-script-host.exe` 放在宿主可执行文件旁。

```powershell
cargo build --locked --release -p html-gallery -p gpui-html-script-host --features html-gallery/script-client
cargo run --locked --release -p html-gallery --features script-client -- --fixtures fixtures/html
```

1. 单击标签切换报告、表格、布局、图片、代码和交互页。关闭后可按编号重开。拖动选择文字，双击选词，三击选段，按 `Ctrl+C` 复制。静态和交互页均可按 `Ctrl+F` 忽略大小写查找，按 `Enter` 或 `Shift+Enter` 前后跳转。
2. 在预览区用滚轮滚动，按住 `Shift` 横向滚动，或拖动嵌套容器的滚动条。右键可复制、全选或操作有效链接，悬停链接可在状态栏预览地址。单击 `<summary>` 可在静态页展开详情。`Ctrl++`、`Ctrl+-`、`Ctrl+0` 分别放大、缩小、还原。工具栏可切换文档与阅读模式、查看源码或刷新。单击“分屏”可固定当前源的静态副本，在左侧切换标签对照阅读。
3. 打开“诊断 Diag”，查看活动、温存、冷存文档数、待释放数、脚本进程数及场景和图片开销。`null` 表示没有采集到该指标。
4. 切到 [06 交互页](fixtures/html/06-interactive/benchmark.html)，初始仍是静态预览。确认来源可信后单击“授权交互”，尝试计数、中文输入、折叠详情、Promise 和定时器。切走会暂停脚本。单击“停止交互”返回原始静态内容，在诊断面板观察辅助进程退出。停止前请保存需要的临时输入。

## 接入已有窗口

在宿主的 `Cargo.toml` 中从 crates.io 引入组件。静态版本无需额外特性。需要交互时，为 `gpui-html` 依赖添加 `features = ["script-client"]`，并安装同版本的 `gpui-html-script-host`（`cargo install gpui-html-script-host --version 0.1.0`）放到宿主可执行文件同目录。

```toml
[dependencies]
gpui-html = "0.1.0"
gpui-kit = "=1.2.0"
```

复用宿主已初始化的 Kit 和事件循环。每个窗口持有一个 `Entity<HtmlSession>`，在面板初始化时调用一次 `open_preview`，在 `Render::render` 中将 `preview_panel(&self.session)` 放入有确定尺寸的容器。

```rust
use gpui_html::{
    HtmlConfig, HtmlError, HtmlServices, HtmlSession, HtmlSource, HtmlView,
    OpenOptions, ProjectRoot,
};
use gpui_kit::{App, AppContext as _, Entity, Styled as _};
use std::sync::Arc;

fn open_preview(cx: &mut App, root: ProjectRoot) -> Result<Entity<HtmlSession>, HtmlError> {
    let services = HtmlServices::new(Arc::new(root));
    let session = cx.new(|cx| HtmlSession::new(HtmlConfig::default(), services, cx));
    session.update(cx, |s, cx| {
        let source = HtmlSource::Inline(Arc::from("<h1>月报</h1><p>正文</p>"));
        s.open(1, source, OpenOptions::default(), cx)?;
        s.activate(1, cx)
    })?;
    Ok(session)
}

fn preview_panel(session: &Entity<HtmlSession>) -> HtmlView {
    HtmlView::new(1, session.clone()).selectable(true).size_full()
}
```

- 用 `ProjectRoot::new("fixtures/html")?` 授予明确的本地资源目录，或实现 `ResourceResolver`。相对图片路径按 `OpenOptions.base` 目录解析。文件读取是同步操作，大文件可先在后台解析为 UTF-8 快照，再用 `HtmlSource::Inline` 提交。
- `open` 登记标签，`activate` 切换活动文档，隐藏整个面板时调用 `set_visible(id, false, cx)`。更新内容时给 `update_source` 或 `update_stream` 传递递增的修订号和完整快照。流式更新最后一次传 `finished = true`。
- 通过 `cx.subscribe_in` 订阅 `HtmlEvent` 并保留订阅句柄。用 `Ready`、`Diagnostic`、`Released` 跟踪加载与释放，响应 `FindRequested` 显示查找框，订阅 `LinkHovered` 显示或清除链接预览。用 `metrics()` 读取阶段耗时，用 `resource_usage()` 按场景版本和资源标识查账。用 `find` 向后查找，`find_in_direction` 指定方向，`find_count` 读取当前序号与总数。查询限制为 4096 字节，匹配区间最多占用 1 MiB，超限会报告 `ResourceLimit`。完整接法见 [GalleryView](examples/html-gallery/src/ui.rs)。
- 仅在原生界面确认可信后调用 `let grant = s.grant(id)?;` 和 `s.request_interactive(id, grant, cx)?;`。授权绑定工作区、文档版本和内容摘要。宿主可提供 `PermissionBroker` 增加审核。调用 `return_to_static` 撤权，刷新或换源也会使旧授权失效。**独立进程不提供安全沙箱保证，请勿授权不可信内容。**
- 默认每会话一个活动标签、一个温存名额，其余冷存。冷切时可短暂显示无命中区的缩略图。将 `max_visible_tabs` 设为 2 后可用 `split(id, cx)` 建立独立静态面板，销毁返回的实体即可归还名额。副本不继承脚本授权和未保存的输入。未保存输入可能延后交互会话的回收。使用 `HtmlConfig::from_toml_str` 读取[配置](docs/architecture/configuration.md)，运行中用 `configure` 更新。实际默认值与校验见 [config.rs](crates/gpui-html-protocol/src/config.rs)。

## CSS 与 DOM 能力

Gallery 创建会话时调用 `HtmlSession::new(config, services, cx).with_author_defaults(true)`。浅色文档模式下，宿主不注入 `--gpui-*` 主题变量，页面可以使用自己的字体、配色和 `var(--gpui-link, …)` 等回退值。深色和阅读模式仍使用宿主主题。普通会话默认关闭该选项。直接构造 `HtmlTheme` 时可用 `..Default::default()` 保留原有行为，或显式设置 `author_defaults`。

| 范围 | 当前支持 | 限制与处理 |
|---|---|---|
| HTML 与 CSS | 标题、段落、列表、表格、代码块，内联样式、`<style>`、基本 Flex/Grid、CSS 变量和媒体查询。静态组件通过 `ResourceResolver` 按 `OpenOptions.base` 加载本地相对样式表 | 拒绝远程样式表和含 `@import` 的外置样式表。交互进程无文件访问，示例仅对受信交互语料[预先内联](examples/html-gallery/src/fixtures.rs)样式 |
| 表格 | `colgroup` 与 `col` 列宽、固定布局、跨行跨列、折叠边框、单元格垂直对齐与 `nowrap` | 每表最多 32,767 行和 32,767 列，单页各表行数与列数乘积之和最多 131,072，超限返回 `ResourceLimit`。首行单元格宽度混合百分比和长度的 `calc()` 返回 `EngineError` |
| 文字与主题 | 系统字体、粗体、斜体、下划线、跨行选择，主题变量如 `--gpui-foreground`、`--gpui-link` | 阅读模式覆盖字号、行高、配色和正文宽度。复杂双向文本、字体回退和字形定位可能与浏览器不同 |
| 图片 | 本地相对路径及 Base64 `data:image/…` 的 PNG、JPEG、WebP、GIF。静态布局读取固有尺寸。同源图按本场景最大目标尺寸解码，支持透明度、常用背景图尺寸、定位和平铺 | 动图仅显示首帧。背景图不支持固定附着及 `space`、`round` 平铺。交互页建议指定图片宽高 |
| 图形 | 边框、路径、圆角裁剪、二维仿射命中、线性／椭圆径向／锥形渐变和静态内联 SVG。简单图标走路径，复杂渐变与 SVG 文字按预算局部栅格化 | SVG 禁用外链、脚本、图片、`use`、滤镜与内部样式表。旋转文字与图片按包围盒绘制。组透明度、部分渐变和阴影为近似绘制，滤镜、混合模式及非平面变换会给出诊断。Canvas、媒体和 iframe 交给完整浏览器 |
| 脚本与 DOM | 仅授权后执行经典内联脚本。支持基础查询、`matches`、`closest`、`children`、`firstElementChild`、`nextElementSibling`、`dataset`、`textContent`、`classList`、有限的 `style` 和属性读写，白名单节点的创建、追加、删除、`insertBefore`、`replaceChildren` 和 `getBoundingClientRect` | 不执行外部脚本、模块或内联事件属性。不支持 `innerHTML`、任意资源地址写入和网络请求。复杂 Web 框架需单独评估 |
| 交互与调度 | 按钮、密码掩码、多行输入、粘贴、按词移动、鼠标拖选、键盘框选、复选框、单选框、单选下拉菜单、事件坐标与修饰键、冒泡、Promise、`setTimeout`、`setInterval` 和限频的 `requestAnimationFrame` | 不支持捕获监听与完整表单行为。详见 [JS 接口](crates/gpui-html-script-host/src/bridge.js) 和 [DOM 白名单](crates/gpui-html-script-host/src/dom_bridge.rs) |

## 故障与回退

- `ParseLimit` 或 `ResourceLimit` 时检查源码和诊断。单页 HTML 上限 2 MiB，累计 CSS 上限 1 MiB，单个图片文件上限 8 MiB。解码和纹理另受预算约束。
- `ResourceDenied` 时检查授权根目录、相对路径和 `base`。预览不下载远程子资源。页内锚点在组件内处理，校验通过的 HTTP(S) 外链产生 `LinkRequested`。宿主可注入 `BrowserDelegate` 并调用 `open_browser`。示例通过系统浏览器打开外链，“完整浏览器”按钮重开最近一次有效外链。离线文档需要完整网页能力时由产品宿主提供入口。
- `ScriptUnavailable` 时检查客户端特性和同目录辅助程序。`ScriptDenied` 时检查活动页是否就绪、流式更新是否结束及授权是否仍匹配。脚本超时、内存超限或协议错误后先查看诊断，修复后再手动授权。
- 本仓库没有旧预览实现。产品接入时保留原默认后端及切换开关。回退前暂停源更新和输入，保存源、缩放与位置，停止交互并逐页 `close`，核对旧 `Stamp` 的 `Released` 回执及辅助进程归零，再恢复旧后端。详见[宿主接入与回退](docs/records/integration.md)。

## 验证与基准

按 [CI 与测试命令](docs/verification/testing-and-ci.md) 检查默认静态构建、脚本客户端和独立辅助进程。Windows 桌面基准会启动真实的 Release 示例。先按上文构建交互版，再从根目录运行。

```powershell
cargo run --locked --release -p html-bench -- --scenario all --quick --runs 1 --out target/win-bcd
```

`all` 交错执行 B 组全常驻、C 组日常策略、D 组交互循环。单独测静态页用 `--scenario six-static`，追加 `--retain-all` 切到 B 组。上面的快速实测命令用于流程验证。正式跑五轮需移除 `--quick` 并设置 `--runs 5`，同时确保机器和显示条件符合验收方案。输出目录包含 `report.md`、汇总 JSON、CSV、原始 JSONL 和 `anomalies.log`。对照[验收口径](docs/verification/windows-benchmark.md)与[实测报告](docs/records/benchmark-report.md)判断是否可切换默认后端。

更多资料见[设计文档](docs/README.md)、[依赖记录](docs/records/dependencies.md)及[第三方许可清单](THIRD_PARTY_NOTICES.md)。
