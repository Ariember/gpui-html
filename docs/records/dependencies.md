# 依赖锁定、Windows 构建与第三方许可清单

> [实测与锁定记录目录](README.md) · [系统架构与依赖策略](../architecture/system-architecture.md#3-依赖选择策略) · [M0 / M5 里程碑](../delivery/milestones.md)  
> 宿主 Monorepo 嵌入路径为 `docs/gpui-html/dependencies.md`。

**2026-12-30** · Windows x64 MSVC · 独立工作区。构建与依赖隔离核验通过。对外打包采用第 6 节的替代字体构建。

[Cargo.lock](../../Cargo.lock) 的 SHA-256 为 `B606778A83FA0A569AE94D86601C401E2B7D692525255ACD01949BC13403F04E`。

## 1. 核心依赖锁定清单

[工作区清单](../../Cargo.toml) 采用 Rust 2024、resolver 3。六个本地包均为 0.1.0，外部依赖来自 crates.io，无 Git 依赖或本地补丁。未提供既有业务宿主，类型唯一性结论仅覆盖本工作区的组件与示例。

| 依赖 | 锁定版本 | 来源 | 所属包 | 实际用途与核验 | 声明许可 |
|---|---|---|---|---|---|
| `gpui-kit`、`gpui-base`、`gpui-component`、`gpui-kit-assets` | 均为 1.2.0 | crates.io | gpui-html、html-gallery | 示例调用 `gpui_kit::init`，组件与窗口经 Kit 共享 `Entity<HtmlSession>` 和主题 | Apache-2.0 |
| `gpui`、`gpui_platform` | 均为 0.3.0 | crates.io | Kit 传递引入 | `gpui-pre` 特性解析到唯一的 GPUI，主包特性树未启用 `gpui-fast` | Apache-2.0 |
| `blitz-html`、`blitz-dom`、`blitz-traits` | 0.2.0、0.2.4、0.2.0 | crates.io | gpui-html-engine，helper 共用 HTML 与 DOM | `HtmlDocument::from_html`、`BaseDocument::resolve` 和原生绘制适配器使用同一套 DOM 类型 | MIT OR Apache-2.0 |
| `peniko` | 0.5.0 | crates.io | gpui-html-engine | [绘制适配器](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs) 直读 Blitz 布局和样式，输出协议场景 | MIT OR Apache-2.0 |
| `euclid` | 0.22.14 | crates.io | gpui-html-engine | 变换矩阵与几何运算，复用已锁定的传递依赖 | MIT OR Apache-2.0 |
| `stylo`、`taffy` | 0.8.0、0.9.2 | crates.io | gpui-html-engine，helper 也使用 Stylo | 样式计算、元素匹配与 Blitz 布局 | 分别为 MPL-2.0、MIT |
| `parley`、`fontique` | 均为 0.6.0 | crates.io | gpui-html-engine 及传递依赖 | 排版与字体选择，`blitz-dom` 启用 `system_fonts` | Apache-2.0 OR MIT |
| `html5ever`、`unicode-segmentation` | 0.35.0、1.14.0 | crates.io | 引擎、组件 | 输入预检与 Unicode 字素边界 | MIT OR Apache-2.0 |
| `rquickjs`、`rquickjs-core`、`rquickjs-sys` | 均为 0.15.0 | crates.io | 仅 gpui-html-script-host | 内附 QuickJS-NG 0.18.0，使用原生分配器，限额实测见第 3 节 | MIT，含 `quickjs/LICENSE` |
| `async-channel`、`accesskit` | 2.5.0、0.24.1 | crates.io | 组件、示例 | 异步通道与无障碍接口 | MIT OR Apache-2.0 |
| `serde`、`serde_json`、`toml` | 1.0.230、1.0.157、0.9.12+spec-1.1.0 | crates.io | 协议及调用方 | 共享协议序列化和配置解析 | MIT OR Apache-2.0 |
| `image`、`url`、`percent-encoding` | 0.25.6、2.5.9、2.3.2 | crates.io | gpui-html | 资源解析，显式启用 PNG、JPEG、WebP、GIF 解码 | MIT OR Apache-2.0 |
| `resvg`、`usvg` | 0.49.0 | crates.io | gpui-html-engine | 静态 SVG 解析、路径提取与有界局部栅格化，禁用外部图片解析 | MIT OR Apache-2.0 |
| `cssparser` | 0.35.0 | crates.io | gpui-html | 对外置样式表检查转义的 `@import` | MPL-2.0 |
| `base64`、`regex` | 0.22.1、1.13.2 | crates.io | 引擎及组件 | 图片数据编码与解码、忽略大小写的字面查找 | MIT OR Apache-2.0 |
| `sha2`、`windows-sys`、`anyhow` | 0.10.9、0.61.2、1.0.105 | crates.io | 组件、示例、基准工具按需使用 | 内容摘要、Windows 进程管理与采样、工具错误处理 | MIT OR Apache-2.0 |

各包共用工作区版本，未单独引入日志框架。完整的 [第三方包清单](../../THIRD_PARTY_NOTICES.md) 含 546 个包版本，覆盖 Windows 目标全部特性、构建期及可选依赖。更新锁文件时用 `python tools/notices.py` 重建清单，重查特性、重复版本及随包资产。分发时还须按实际使用范围附上适用的上游版权声明与许可全文。

## 2. Windows x64 构建方式与工具链要求

- [工具链](../../rust-toolchain.toml) 固定 Rust 1.100.1，目标为 `x86_64-pc-windows-msvc`，含 rustfmt、Clippy。安装 Visual Studio Build Tools 的 MSVC x64 C/C++ 工具与 Windows SDK。
- `rquickjs-sys` 通过 `cc` 编译随包 C 源码，使用已生成的 MSVC 绑定。此组合无需另装 QuickJS 或为它运行 bindgen、安装 clang。仓库无专用环境变量或 `.cargo/config.toml` 要求。
- `default-members` 排除 helper。纯静态命令 `cargo check --locked -p gpui-html --no-default-features` 已通过。示例的 `script-client` 转发至组件，仅编译 IPC 客户端与进程管理逻辑。显式构建三个发布程序的命令见下方。

```powershell
cargo build --locked --release -p gpui-html-script-host -p html-gallery -p html-bench --features html-gallery/script-client
```

本机 Release 文件大小约为 html-gallery 35.8 MiB、gpui-html-script-host 17.2 MiB、html-bench 1.2 MiB。以上为完整 EXE 大小，未拆分单个库贡献。静态部署可省去 helper，基准工具仅供测量。

## 3. 依赖图隔离核验记录

[依赖检查脚本](../../tools/check-dependencies.ps1) 在主包两种配置下检查 `normal,build` 依赖，对 helper 检查特性。三项均通过。下表给出查看对应特性树的命令。

| 核验命令 | QuickJS 绑定 | Servo / WebView2 运行时 | 核验结论 |
|---|---|---|---|
| `cargo tree --locked -e features -p gpui-html --no-default-features` | 无 | 无 | 静态主包无 helper、winit |
| `cargo tree --locked -e features -p gpui-html --features script-client` | 无 | 无 | 与静态路径共享 GPUI、Blitz，新增客户端不链接 JS 引擎 |
| `cargo tree --locked -e features -p gpui-html-script-host` | 仅 rquickjs 系列 0.15.0 | 无 | 无 GPUI，未启用 `allocator` 或 `rust-alloc` |

- 两种主包配置各自都只有一版 `gpui`、`gpui-kit`、`blitz-dom`。检查脚本也拒绝旧绘制中转依赖 `anyrender` 和 `blitz-paint`。`cargo tree --locked -d -p gpui-html` 显示的多版本包括 html5ever 0.27.0 / 0.35.0、taffy 0.9.2 / 0.16.1、sha2 0.10.9 / 0.11.3。组件通过协议传递场景，不跨版本交换这些库的内部类型。Stylo 的 `servo` 特性和 `servo_arc` 属于样式栈，未引入 Servo 浏览器运行时。
- [脚本运行时](../../crates/gpui-html-script-host/src/runtime.rs) 在创建上下文前设置 `set_memory_limit`、`set_max_stack_size` 和 `set_interrupt_handler`。默认 24 MiB 运行时限额下，申请 128 MiB 的 `ArrayBuffer` 经真实管道返回 `ScriptOom`，递归与超时测试亦通过。运行时限额不代表整个进程的内存上限。
- 本地记录位于 `target/checks/{features,duplicates,audit,check3,helper2,lint3}.log`。[Windows CI](../../.github/workflows/windows.yml) 列出可复现的检查步骤。依赖检查覆盖隔离和类型来源，未评估第三方漏洞。

## 4. 借鉴或移植第三方代码声明（含 `hui-rs`）

| 上游项目 | 许可证 | 上游提交号 / 版本 | 原始文件路径 | 本项目落盘路径 | 本地修改说明 |
|---|---|---|---|---|---|
| [hui-rs](../overview/references.md) | MIT | 0.9.0（参考版本） | 无 | 无 | 仅架构借鉴，无直接代码移植。自行实现 GPUI 绘制和输入适配，未引入其应用框架。 |

未发现其他直接移植的第三方源码。QuickJS-NG 由上游 `rquickjs-sys` 发布包携带。

## 5. 非代码资产许可证核对（字体、图片与测试样本）

| 资产路径 | 资产类别 | 来源 | 许可证文件与核对结论 |
|---|---|---|---|
| [fixtures/html](../../fixtures/html/) | 六页 HTML、对照样本和预期结果 | 项目内 `generate.py`、`seed.json` 与设计文档样本 | 本项目生成，清单见 `manifest.json`，无外部网页转载 |
| `fixtures/html/04-images/assets/` | 离线 PNG 和损坏图片样本 | 同一生成器 | 本地生成，无第三方图片文件 |
| Windows 系统字体 | 正文与代码字体 | 系统安装的 Segoe UI、Consolas、Microsoft YaHei UI 等 | 运行时匹配，项目未复制系统字体文件 |
| `gpui-kit-assets-1.2.0` | 随包图标 | Lucide 与源自 Feather 的图标 | 包内 `LICENSE-LUCIDE` 列明 ISC 及 MIT，分发时保留相应声明 |
| `blitz-dom-0.2.4/assets/moz-bullet-font.otf` | 内嵌列表标记字体 | Mozilla Bullet 1.0，Blitz 在 `src/lib.rs` 中以 `include_bytes!` 引入 | 发布包未列出该字体单独许可，字体元数据亦无许可字段。未确认前不分发含该字体的普通构建。 |
| `tools/distribution.py` 的列表标记 | 构建时生成的 OTF | 项目代码用几何轮廓绘制圆点、方块、空心圆和方向标记 | 生成时不读取系统字体或上游字形，分发构建仅嵌入替代字体。 |

## 6. 分发构建

从仓库根目录运行以下命令。构建工具使用 Python 3.11 及以上版本，本轮验证使用 fontTools 4.62.1。该工具仅在构建机生成字体。

```powershell
cargo fetch --locked
python -m pip install fonttools==4.62.1
python -B -m unittest discover -s tools -p test_distribution.py
python -B tools/distribution.py build
python -B tools/distribution.py verify
./tools/gallery-smoke.ps1 -Bin target/distribution/release
```

[构建脚本](../../tools/distribution.py) 按锁文件校验本地 `blitz-dom` 包，在 `target/distribution/overrides` 中生成隔离副本。Cargo 以离线锁定模式加载副本，并用元数据检查实际依赖路径。注册表和工作区锁文件保持不变。

打包时从 `target/distribution/release` 选取通过校验的程序，随附语料和适用的版权、许可文本。校验会扫描三个 EXE，拒绝仍含上游字体的产物，并检查 Gallery 和脚本宿主均含替代字体。本轮生成的 OTF 的 SHA-256 为 `4138e95bb0f51e6bfebb6ac508f8cda335a42c67ffbdbdbd0abe5dfde6e6ffdc`。普通 `target/release` 构建仅用于开发和测试。
