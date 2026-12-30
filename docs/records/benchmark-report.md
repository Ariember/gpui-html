# Windows 六标签快速实测

2026-12-30 · Windows x64 MSVC · Release · `official_eligible=false`

本次按约定执行完整自动化套件和 **B → C → D 各 1 轮快速实测**，另跑空白、相同内容、缺少 helper 三个对照。三组主测试共 433 个采样点、72 条切换事件，0 轮失败，0 项断言失败。**缺少旧路径对照**，A、E 均为 `null`。本次结果仅供功能核对和后续回归参考，不能据此判定达到[正式验收门槛](../verification/windows-benchmark.md#4-第一轮通过条件)或切换产品默认后端。

## 1. 环境和口径

| 项目 | 本次条件 |
|---|---|
| 机器 | Windows 11 专业版 10.0.26200，Core i9-14900HX，32 逻辑核心，内存 33,954,418,688 B（31.62 GiB） |
| 显示 | RTX 4080 Laptop GPU，驱动 32.0.16.2140，屏幕 2560×1440。系统还报告两块虚拟显示适配器，详见原始机器记录 |
| 实际预览区 | 宿主上报 1920×1080 逻辑像素，125% DPI，物理 2400×1350。未测 100% 的 1080p 和 200% 的 4K |
| 构建 | Rust 1.100.1，系统默认分配器。起始目录无 Git，提交号为 `null`。[锁文件摘要与依赖](dependencies.md) |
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

统一测试发现 Blitz 绘制层全局计数会在跨线程绘制时溢出。现仅串行保护 `paint_scene`，新增 4 线程回归用例，含该用例的渲染测试连续 9 轮通过。退出测试改为先消费 quit 回执再校验退出码，基准工具也将无回执、超时或异常退出判为失败。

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
