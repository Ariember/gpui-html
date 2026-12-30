# 系统架构与依赖策略

> 返回：[文档中心](../README.md) · 上一步：[交付边界与落地前检查](../overview/scope-and-boundaries.md) · 下一步：[项目目录与文件夹规范](directory-structure.md)

## 1. 核心架构：一份布局引擎，两条执行路径

`gpui-html` 采用“**单一共享布局引擎 + 静态/交互双执行路径 + 宿主现有窗口原生绘制**”的分层架构，在不引入第二套应用主循环的前提下隔离静态渲染与按需脚本。

```mermaid
flowchart TD
    A["宿主标签与预览面板"] --> B["HtmlSession 与权限判断"]
    B -->|静态| C["进程内文档线程"]
    B -->|受信脚本| D["按需启动的脚本进程"]
    B -->|用户请求完整网页| E["宿主浏览器入口"]
    C --> F["Blitz 布局与场景提取"]
    D --> G["QuickJS 和同一套布局代码"]
    F --> H["有界场景与资源通道"]
    G --> H
    H --> I["GPUI Kit 自定义 Element"]
    I --> J["窗口绘制、选择与输入"]
    J -->|带版本的输入| B
```

### 单一权威文档约束

- 两条执行路径共用同一份 `gpui-html-engine` 代码。
- **同一个标签同一时刻只有一个权威文档**：
  1. 静态切换到交互时：先保存可恢复状态 → 使静态任务与代次失效 → 释放原静态 DOM → 再由脚本进程重建文档。
  2. 交互失败或撤权时：销毁脚本会话与进程 → 从源内容重新打开静态页。
  3. 宿主进程不再保留另一份同页 DOM。

### 为什么采用独立的脚本进程（helper）

- **静态零负担**：静态预览路径下，主程序不包含 QuickJS 初始化，也不链接 `rquickjs` / `rquickjs-sys`。
- **按需启动、彻底回收**：辅助进程在首次获得用户受信授权后才启动，最后一个交互会话结束后退出，连同 JS 堆、线程和代码映射一并交还操作系统。
- **显式记录代价**：首次进入交互会引入进程启动与握手延迟，跨进程场景与资源传输必须计入性能与内存预算，并在 [Windows 实测报告](../records/benchmark-report.md) 中如实记录。
- **安全定位红线**：辅助进程属于**故障隔离手段**（防止脚本 OOM、死循环或原生崩溃拖垮宿主），**不能**把它描述为完整安全沙箱（详见 [来源、资源与能力控制](../design/security-and-resources.md)）。

---

## 2. Crate 依赖拓扑与隔离红线

为保证默认静态构建绝不引入 QuickJS、Servo 或 WebView2，同时确保布局引擎可在进程内线程与独立辅助进程之间复用，工作区严格遵循有向无环依赖（DAG）：

```mermaid
flowchart LR
    P["gpui-html-protocol\n纯值类型 / 协议 / 限额 / 错误"]
    E["gpui-html-engine\nBlitz 适配 / 场景提取 / 命中"]
    C["gpui-html\nGPUI Kit 组件 / Session / 预算 / 静态 Worker"]
    H["gpui-html-script-host\n独立可执行文件 / QuickJS / DOM 桥接"]
    G["html-gallery\n独立六标签演示宿主"]
    B["html-bench\n语料 / 采样 / 基准工具"]

    KIT["gpui-kit (宿主锁定源)"]
    BLITZ["blitz-html / blitz-dom / blitz-paint"]
    QJS["rquickjs (仅 helper)"]

    E --> P
    E --> BLITZ

    C --> P
    C --> E
    C --> KIT

    H --> P
    H --> E
    H --> QJS

    G --> C
    G --> KIT

    B --> P
```

### 核心隔离规则

1. `gpui-html-protocol` 是最底层纯数据契约包，不依赖 GPUI、Blitz 文档或任何 JS 运行时。
2. `gpui-html-engine` 仅封装 Blitz 文档与场景提取，不依赖 GPUI、窗口句柄或 QuickJS；因此可同时被 `gpui-html`（进程内静态线程）和 `gpui-html-script-host`（独立交互进程）直接复用。
3. `gpui-html` 是面向宿主的唯一组件入口，禁止直接或传递依赖 `rquickjs`、`rquickjs-sys`、独立窗口运行时（如 `hui::App::run` / Winit 外壳）、Servo 或 WebView2。
4. `gpui-html-script-host` 是独立二进制包，禁止依赖 GPUI 或宿主内部命令总线，仅通过受限 IPC 与 `gpui-html` 通信。
5. `html-bench` 通过进程边界拉起实际 Release 宿主（`html-gallery` 或 `--host` 指定业务宿主），不将宿主内部私有状态硬编码进采样器。

---

## 3. 依赖选择策略

| 依赖 | 已核对的参考接口 | 使用要求 |
|---|---|---|
| GPUI Kit | 公开入门示例使用 `gpui-kit 1.2.0`，见 [查阅入口 [1]](../overview/references.md#1-15-查阅清单) | 宿主锁定版优先。示例与产品使用同一来源，统一通过 Kit 或宿主适配层导入，避免引入两套不兼容的 `Entity<T>` |
| Blitz | `blitz-html 0.2.0`、`blitz-dom 0.2.4`、`blitz-paint 0.2.1` 的独立文档，见 [查阅入口 [6–8]](../overview/references.md#1-15-查阅清单) | 这些是查询样本，尚未验证成套兼容。按依赖树选择一组相容版本或同一提交，验证 `BaseDocument` 与 `anyrender` 类型唯一 |
| hui-rs | `0.9.0`，见 [查阅入口 [9–10]](../overview/references.md#1-15-查阅清单) | 借鉴布局结果到 GPUI 绘制、输入的处理。默认不引入完整应用框架（严禁调用 `hui::App::run`） |
| rquickjs | `0.15.0` 的 Runtime 文档，见 [查阅入口 [11]](../overview/references.md#1-15-查阅清单) | 只由 `gpui-html-script-host` 依赖。锁定可在 Windows MSVC 目标构建的组合，检查 C 工具链、实际 QuickJS 实现与分配器特性（避免 `set_memory_limit` 失效） |
| 其他基础库 | 现有通道、序列化、URL、图像、字体与日志库 | 先复用宿主现有依赖，避免重复图形栈和线程池。所有新增依赖须说明体积、维护状态与许可证 |

---

## 4. Feature 开关与构建隔离规范

### Crate 级 Feature 设计

- **`gpui-html` 默认启用纯静态路径**：`default = []`（不依赖 IPC 启动逻辑，更不依赖 QuickJS）。
- **`script-client` 可选 Feature**：仅在 `gpui-html` 内编译受限 IPC 客户端与 helper 启动/看门狗逻辑；关闭该 Feature 时，用户点击交互入口必须返回明确错误 `ScriptUnavailable`，静态预览功能 100% 正常。
- **完整浏览器能力**：不通过 Cargo Feature 引入 Servo/WebView2，而是统一通过宿主注入的 `BrowserDelegate` 回调提供。

### Workspace 级构建隔离

- 在根 `Cargo.toml` 中通过 `default-members` 显式控制默认编译集合（默认包含 `gpui-html-protocol`、`gpui-html-engine`、`gpui-html` 等静态路径成员，按需通过 `-p gpui-html-script-host` 构建辅助进程）。
- **禁止**在 `gpui-html` 主包的 `build.rs`、`dev-dependencies` 或默认安装流程中隐式构建或运行 `gpui-html-script-host`。
- CI 必须分别检查 `gpui-html`（`--no-default-features` 与 `--features script-client`）的依赖树，确保均不出现 `rquickjs`、`rquickjs-sys`、Servo 或 WebView2 运行依赖（详见 [测试矩阵、命令与 CI](../verification/testing-and-ci.md#2-交付命令契约)）。

---

## 5. 依赖锁定与第三方代码移植规范

实际选定的依赖版本、来源、锁文件摘要、已验证 API、Windows MSVC 构建方式与完整许可证清单必须记录到 [`docs/records/dependencies.md`](../records/dependencies.md)（宿主嵌入式路径为 `docs/gpui-html/dependencies.md`）。

- **借鉴或移植 `hui-rs` 代码时**：`hui-rs` 公开仓库标识 MIT。若直接移植实现，必须保留对应版本的版权声明与许可文本、原始文件路径与上游提交号，并逐条列明本地修改点。
- **非代码资产同样核对**：以实际许可证文件为准，独立核对随包字体、离线测试图片及各传递依赖的许可合规性，并汇总至根目录 `THIRD_PARTY_NOTICES.md` 或依赖记录表。
