# Windows 六标签快速实测

2026-12-30 · Windows x64 MSVC · Release · `official_eligible=false`

第 1–5 节保留原始快速实测记录。原生绘制优化后的工作区复测见[第 6 节](#6-原生绘制优化后的工作区快速回归)，阅读交互、分屏、独立语料及截图对照见[第 7 节](#7-阅读交互与交付回归)。

本次按约定执行完整自动化套件和 **B → C → D 各 1 轮快速实测**，另跑空白、相同内容、缺少 helper 三个对照。三组主测试共 433 个采样点、72 条切换事件，0 轮失败，0 项断言失败。**缺少旧路径对照**，A、E 均为 `null`。本次结果仅供功能核对和后续回归参考，不能据此判定达到[正式验收门槛](../verification/windows-benchmark.md#4-第一轮通过条件)或切换产品默认后端。

## 1. 环境和口径

| 项目 | 本次条件 |
|---|---|
| 机器 | Windows 11 专业版 10.0.26200，Core i9-14900HX，32 逻辑核心，内存 33,954,418,688 B（31.62 GiB） |
| 显示 | RTX 4080 Laptop GPU，驱动 32.0.16.2140，屏幕 2560×1440。系统还报告两块虚拟显示适配器，详见原始机器记录 |
| 实际预览区 | 宿主上报 1920×1080 逻辑像素，125% DPI，物理 2400×1350。未测 100% 的 1080p 和 200% 的 4K |
| 构建 | Rust 1.100.1，系统默认分配器。历史基线起始目录无 Git，提交号为 `null`。当前版本另见[锁文件摘要与依赖](dependencies.md) |
| 离线语料 | [gpui-html-win-6tab-v1](../../fixtures/html/manifest.json)，合成数据，种子 20260401，48/48 文件摘要通过。清单 SHA-256 为 `75bb10028ae00515a169356a40432482537ae0fbf922d4be8a4be7062127dd58` |
| 进程 | 按 PID 和创建时间去重。B/C/D 的 html-gallery.exe 分别为 13360、41000、11744。D 还观测到 gpui-html-script-host.exe 和 conhost.exe 子进程，详见每轮 observed_processes。排除 html-bench.exe，最终采样未发现无法归属的进程 |
| 快速流程 | 每组新进程，空壳与单页各等 2 秒取末 1 秒，切回 01 后取 0.5–2 秒和 2.5–4 秒两段。普通切换 12 次，快切 12 次，图片滚动 3 秒，缩放和主题切换，3 轮关闭回收。D 另含 3 轮交互和 1 次强制终止恢复 |

## 2. 内存和切换

Δ 是进程树私有提交相对同轮空壳 C0 的增量。Δ1 采用十进制 MB，其他内存列均为 MiB。工作集和显存为后一采样窗口的独立读数。**后一个窗口仍早于 15 秒温存到期点**，C 和 D 均有 1 活动、1 温存、4 冷存。D 的六页读数在授权前取得。每组仅 1 轮，中位数和最坏轮为同一轮。

| 组别 | 有效 / 失败 | C0 字节 | Δ1 MB（字节） | Δ6 前段 / 后段 | 峰值增量 | 私有工作集 | GPU 专用 / 共享 |
|---|---:|---:|---:|---:|---:|---:|---:|
| B 六文档常驻 | 1 / 0 | 85,139,456 | 17.457（17,457,152） | 100.219 / 93.703 | 162.418 | 91.879 | 69.461 / 6.160 |
| C 日常策略 | 1 / 0 | 84,848,640 | 18.825（18,825,216） | 52.918 / 48.482 | 128.871 | 56.498 | 69.457 / 6.223 |
| D 含交互循环 | 1 / 0 | 84,942,848 | 17.416（17,416,192） | 47.996 / 45.305 | 130.098 | 51.781 | 69.473 / 6.160 |

| 组别 | 温切换 P95 ms（次数） | 冷切换 P95 ms（次数） | 静置 CPU 单核 / 整机 | 关闭后相对 C0 增量，依次 3 轮（MiB） |
|---|---:|---:|---:|---:|
| B | 45.638（12） | 未发生 | 0.000% / 0.000% | 63.281 → 57.164 → 48.656 |
| C | 43.080（6） | 133.493（6） | 1.036% / 0.032% | 73.195 → 67.934 → 43.814 |
| D | 45.010（6） | 122.349（6） | 0.000% / 0.000% | 56.199 → 53.281 → 47.625 |

- 切换用宿主从接收指令到目标场景完成绘制的时间，按最近秩统计，快切记录单列。未用外部光学设备测量显示器呈现时间。
- B 存活 6 份文档。C 在后段比 B 少 45.221 MiB，同时 6 次切换涉及重建。不能把这一次的差异外推为相对旧产品的节省比例。
- 两组附加控制各 1 轮通过。六份空白的后段 Δ6 为 −2.520 MiB，表示该窗口比空壳基线略低，保留原始差值。六份相同内容为 8.479 MiB。未混入主组。

## 3. 空闲、交互与故障恢复

- 三组各约 3 秒的静置段内，新增主动帧、布局、绘制、全视口回读均为 0。静态阶段 helper 和 JS 运行时均为 0。待显示场景采样最大值为 0，另有慢消费者覆盖槽单测。
- [额外 30 秒静置检查](quick/idle-30s.json)覆盖温存到期。活动 / 温存 / 冷存从 1 / 1 / 4 变为 1 / 0 / 5，布局保持 13，场景帧保持 8，全视口回读保持 0，窗口绘制从 9 变为 10。这一段仅用于检查生命周期，未另测过期后稳定内存。
- D 的三次授权至交互就绪耗时为 45.022、74.445、60.115 ms，中位 60.115 ms，含 IPC 和首个交互场景。运行中 helper 私有提交采样为 4,104,192、3,837,952、4,091,904 B。覆盖三次点击、中文输入、Promise、后台暂停与恢复。停止清理最长 64.779 ms，宿主与系统观测的 helper 及 VM 均归零。额外强制终止本轮 helper 后，宿主存活，回退静态、重新授权和最终释放均成功。
- 各组 3 轮关闭后，文档、待交付场景、解码存活字节、场景字节、JS 运行时和 helper 计数均为 0。进程仍有私有提交，不能由此推断 10 轮平台漂移。
- 在独立目录只放宿主和采样器，静态 C 组再次通过，136 个采样点，宿主未启动 helper。独立的缺包测试还检查授权返回 `ScriptUnavailable` 且可以继续静态切页。

## 4. 功能验证与当前范围

全特性工作区 95 项测试通过，失败和忽略均为 0。默认静态构建、分包测试、格式、Clippy 零警告、两种组件特性及 helper 依赖隔离均通过。真实普通窗口完成启动、响应与关闭，退出码 0。受控窗口连续 3 次完成授权、操作、停止、关闭和退出。脚本故障测试覆盖版本不符、非法帧、递归、超时、超额分配、过期授权及进程异常。

以上历史基线曾对 `paint_scene` 加锁，规避并行绘制时的计数溢出。自 `fc406c4` 起，[绘制适配器](../../crates/gpui-html-engine/src/blitz_adapter/paint_sink.rs) 直接从 Blitz DOM 输出场景，已移除全局绘制锁。当前依赖树也已移除 `blitz-paint` 和 `anyrender`。退出测试改为先消费 quit 回执再校验退出码，基准工具也将无回执、超时或异常退出判为失败。

未验证项包括真实输入法候选窗、跨屏 DPI 迁移、读屏器实操、普通窗口逐像素比对、真实业务页、多窗口压力、主线程最长任务与分阶段耗时、独立握手时间、正式五轮和十轮回收曲线。中文输入命令与预编辑单测无法覆盖真实 IME 全链路。CI 已提供工作流，结果来自本机。旧宿主及浏览器入口尚需产品接入，按[回退顺序](integration.md)保留原默认路径。

## 5. 证据与复现

[主组汇总](quick/win-bcd/summary.csv) · [分轮 CSV](quick/win-bcd/runs.csv) · [详细结果与进程](quick/win-bcd/summary.json) · [逐点采样](quick/win-bcd/samples.jsonl) · [切换事件](quick/win-bcd/switches.jsonl) · [异常日志](quick/win-bcd/anomalies.log) · [控制组](quick/win-controls/summary.json) · [无 helper 对照](quick/no-helper/summary.json)。归档将本机工程路径改为相对路径，原始输出保留在下列命令的输出目录中。

```powershell
cargo fmt --all -- --check
cargo check --locked -p gpui-html --no-default-features
./tools/check-dependencies.ps1
cargo test --locked -p gpui-html-protocol -p gpui-html-engine -p gpui-html
cargo test --locked -p gpui-html --features script-client
cargo test --locked -p gpui-html-script-host
cargo test --locked --workspace --all-features --no-fail-fast
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo build --release --locked -p html-gallery -p html-bench -p gpui-html-script-host --features html-gallery/script-client
./tools/gallery-smoke.ps1 -CheckIdle
./tools/gallery-smoke.ps1 -NoHelper
./target/release/html-bench.exe --scenario all --quick --runs 1 --out target/win-bcd
./target/release/html-bench.exe --scenario controls --quick --runs 1 --out target/win-controls
```

缺少 helper 的对照可在新建空目录中仅复制 `html-gallery.exe` 和 `html-bench.exe`，从项目根目录调用该目录下的采样器，参数为 `--scenario six-static --quick --runs 1 --out target/no-helper/check`。

## 6. 原生绘制优化后的工作区快速回归

2026-12-30 在 Windows 11 上对本轮改动做了 Release 复测。采样器记录的 `fc406c417d17` 是构建时的 HEAD，构建包含当时尚未提交的优化。显示器为 2560×1440，预览区为 2400×1350 物理像素，DPI 为 125%。另有一个采样前已启动的 `html-gallery.exe`（PID 44408），位于基准进程树外，未计入内存统计。

全特性工作区测试通过 153 项，无失败或忽略。格式、静态构建、依赖隔离、Clippy 和 Release 构建均通过。窗口冒烟检查观察到以下结果。

- 第一页正文向下滚动 32 px 再回到顶部，绘制计数为 1 → 3 → 4，Worker 出帧计数始终为 1，布局计数始终为 2。此结果仅覆盖静态页预取区内的小幅滚动。
- 空闲 30 秒后温存文档从 1 降至 0，冷存从 4 增至 5，未新增布局、Worker 出帧或 helper 启动。期间绘制计数从 10 增至 12。关闭全部标签后场景、解码图片和 helper 均已释放。
- 缺少 helper 时收到 `ScriptUnavailable`，静态预览仍可用。

合成语料通过 48/48 文件校验。B、C、D 各运行一轮，共 433 个采样点，各组均通过快速空闲检查，断言失败和全视口读回均为 0。

| 组别 | 六页稳定增量（MiB） | 峰值增量（MiB） | 温切 P95（ms） | 冷切 P95（ms） |
|---|---:|---:|---:|---:|
| B 全常驻 | 95.732 | 177.141 | 46.516 | 无冷切 |
| C 日常策略 | 48.262 | 131.977 | 45.415 | 138.155 |
| D 交互循环 | 44.164 | 130.719 | 43.391 | 127.877 |

D 组 helper 冷启动 63.209 ms，停止清理最慢 58.949 ms。单轮样本只用于检查流程与回归，`official_eligible=false`。仍需在指定的 1080p / 100% 和 4K / 200% 环境完成五轮交错实测、十轮回收及产品宿主对照。

按第 5 节构建并执行两条窗口冒烟命令后，在仓库根目录运行以下命令。原始报告、CSV、JSONL 和异常日志保留在本机输出目录。

```powershell
./target/release/html-bench.exe --scenario all --quick --runs 1 --out target/parallel-quick-bcd
```

## 7. 阅读交互与交付回归

本轮沿用 Windows 11、125% DPI、2400×1350 物理预览区。先按第 5 节构建 Release。工作区全特性测试通过 214 项，分发构建工具通过 3 项单元测试。静态特性检查、格式、依赖隔离与 Clippy 通过。另行构建并核验了[替代列表字体的版本](dependencies.md#6-分发构建)。

### 窗口与预算

- 带 helper 与移除 helper 的两条冒烟路径均打开六页。缺失 helper 时返回 `ScriptUnavailable`，仍能切回静态页。带 helper 的窗口执行脚本点击、输入、切换、停止与分屏。关闭面板后核对存活文档、待显示场景、解码及缩略图的用量与预留。
- 第 01 页在预取区内上下滚动各 32 px，Worker 出帧始终为 1，布局次数始终为 2。切回第 01 页后空闲 30 秒，温存从 1 降至 0，冷存从 4 增至 5。出帧数和布局数未增加。温存过期时窗口有重绘，保留绘制计数与 Worker 计数的区别。
- 在同一窗口分屏时，主面板从 2400 缩至 1199 物理像素宽。左右两侧各自完成绘制，版本标识相互独立，超出两个面板的申请被拒绝。另启动两个独立宿主进程，每窗打开六页并完成 100 次切换，关闭后各自的文档、场景、解码图、缩略图和辅助进程均归零。这个压力测试不覆盖同进程多窗口争用。
- `HtmlSession::metrics()` 的 `timings` 记录解析、样式布局、提取、纹理准备、绘制、首屏和可输入耗时。未执行的阶段保留 `null`。上传按 CPU 侧纹理准备计时，首屏截至 GPUI 绘制命令提交，最长任务只覆盖组件测量的 UI 回调。显示器实际呈现时间未采集。用 `resource_usage()` 可按会话、标签、代次与资源定位占用，共享数据的各引用不能简单求和。

### 语料回归

两组均走静态文档路径，使用 1920×1080 CSS 像素。测试逐页建立本地资源根目录，不授权脚本或网络。独立样本只保留汇总，未将源文件或内容写入仓库。首屏生成只说明组件交付了场景，不能据此判断每个内容元素都已还原。

| 样本口径 | 文件数 | 生成首屏 | 无诊断 | 有文字 | 有图片资源 |
|---|---:|---:|---:|---:|---:|
| 仓库合成 HTML，含控制组 | 20 | 20 | 20 | 14 | 1 |
| 独立目录中的文本文件 | 155 | 155 | 114 | 145 | 3 |
| 其中带完整文档标记的子集 | 79 | 79 | 40 | 72 | 2 |

独立目录共有 764 个 HTML 扩展名的文件，按文件头排除 609 个图片附件。剩余文本中，前 1024 字节含 `<!doctype html` 或 `<html` 的 79 份归入文档子集，其他片段仍计入文本文件总数。子集中 35 份有资源拒绝，7 份提示需要完整浏览器，1 份触及资源限额。各类诊断可重叠。

### Chromium 首屏对照

使用外部 `PrintWindow` 仅抓取受测进程的客户区。参照端为离线 Chromium 153.0.8010.12，禁用脚本，预览尺寸与 DPI 一致。每个通道按 0–255 计算平均绝对差，数值用于定位差异，没有通过门槛。表格列宽、目录换行和代码行距仍有可见差异。引擎内的全视口读回计数与测试脚本的外部截图分开记录。

| 页面 | 01 报告 | 02 表格 | 03 布局 | 04 图片 | 05 代码 | 06 静态交互页 | CSS 边界 |
|---|---:|---:|---:|---:|---:|---:|---:|
| 平均绝对差 | 12.44 | 12.97 | 10.01 | 2.88 | 8.52 | 4.72 | 0.60 |

### 复现与待验收项

截图检查依赖本地 Python 的 Pillow、NumPy、Playwright 和配套 Chromium。两个窗口脚本分别输出过程记录和汇总，截图检查另存原图。每次运行使用新输出目录。

```powershell
./tools/gallery-smoke.ps1 -CheckIdle
./tools/gallery-smoke.ps1 -NoHelper
./tools/gallery-multi-window.ps1 -Windows 2 -Switches 100
./tools/gallery-visual.ps1
cargo test --release --locked -p gpui-html --lib worker::corpus::static_corpus -- --nocapture
```

另开一个 PowerShell 会话，设置 `GPUI_HTML_LOCAL_CORPUS` 为授权的独立样本目录，并设置 `$env:RUST_MIN_STACK='8388608'`，再运行上述最后一条命令。避免把该变量带入合成组。

正式验收须在相同代码、二进制、语料与机器上按以下顺序执行。第一条要求 1920×1080 物理预览区及 100% DPI，第二条要求 3840×2160 及 200% DPI。移除其他测试宿主的干扰后，在每个档位运行五轮 B/C/D 交错测试，最后用第三条命令核对资格、指标与十轮回收证据。

```powershell
./target/release/html-bench.exe --scenario all --runs 5 --out target/win-1080p
./target/release/html-bench.exe --scenario all --runs 5 --out target/win-4k
./tools/verify-benchmark.ps1 -Main target/win-1080p -Stress target/win-4k
```

本机的 125% DPI 数据不具备上述双档验收资格。真实中文输入法候选窗与预编辑、跨屏 DPI 和缩放组合、Narrator 或 NVDA 操作仍待实机验证。独立样本目录没有提供产品预览入口，旧 Servo 的 A 组、可选 E 组和实际回退演练仍缺失。继续维持产品原默认后端，按[接入与回退顺序](integration.md#迁移和回退顺序)逐项验证。
