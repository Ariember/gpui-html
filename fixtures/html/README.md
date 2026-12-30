# `fixtures/html/` 离线测试语料与控制组

本目录存放 `gpui-html` Windows 六标签验收与回归测试使用的全离线合成语料、本地 PNG 图片资源、两个必建控制组、期望断言以及确定性种子生成器。

- 规范依据：`docs/verification/windows-benchmark.md`、`docs/architecture/directory-structure.md`、`docs/design/native-rendering.md`、`docs/design/quickjs-interactive.md`、`docs/design/security-and-resources.md`。
- 所有资产均为合成样本（`corpus_kind: "synthetic"`），不含真实用户数据、敏感信息或任何外网外链；所有页面资源均相对于各自页面目录引用。
- 固定种子记录在 `seed.json`，完整文件列表与 SHA-256 摘要记录在 `manifest.json`。

## 目录结构

| 路径 | 用途 |
|---|---|
| `seed.json` | 固定随机种子、语料版本与输入前置限额常量 |
| `generate.py` | 纯 Python 3 标准库确定性语料与 PNG 生成器 |
| `manifest.json` | 全量文件清单、字节大小、SHA-256 内容摘要与分组索引 |
| `01-report/index.html` | 60 段中英文报告、标题、嵌套列表、10 个锚点（`#sec-01`..`#sec-10`）与本地相对链接 |
| `02-table/index.html` | 200 行 × 8 列宽表（2560px 横向溢出）、数字、长列名与远端可点击链接 |
| `03-layout/index.html` | 40 张卡片、Flex/Grid、CSS 变量（含 `--gpui-*`）、圆角、阴影、四档响应式断点与高局部 `z-index` 遮挡检查元素 |
| `04-images/index.html` | 6 张不同 `1600×900` 本地 PNG（各重复 1 次，共 12 处同规格展示）+ 1 张破图（`assets/img-broken.png`） |
| `05-code/index.html` | 1,500 行预格式化代码、超长行、中文注释、Emoji、组合字素与 BiDi 样例、行锚点（`#line-0001`..`#line-1500`） |
| `06-interactive/index.html` | 严格按文档的交互最小冒烟页（`#status` / `#inc` / `#n`） |
| `06-interactive/benchmark.html` | 交互基准页（沿用 `#inc`/`#n`/`#status`，含 `input#name`、显示/隐藏按钮、Promise 微任务、定时器与日志） |
| `06-interactive/static.html` | 06 页无脚本静态公平对照页（用于 A/B/C 组静态基线对照） |
| `controls/six-blank/01..06/index.html` | 控制组 1：六份独立空白 HTML 页（定位引擎底噪） |
| `controls/six-identical/01..06/index.html` | 控制组 2：同一静态页的六个独立实例（逐字节相同内容摘要，用于验证 6 份独立滚动位置） |
| `expected/` | 预期纯文本复制字符串、表格命中目标、响应式断点、图片规格/破图、代码查找与交互状态断言 |

## 重新生成

在仓库根目录执行（仅需 Python 3 标准库，无第三方依赖）：

```powershell
python fixtures/html/generate.py
```
