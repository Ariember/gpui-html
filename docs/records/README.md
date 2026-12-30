# 实测与锁定记录目录（`docs/records/`）

> 返回：[文档中心](../README.md) · 目录规范：[项目目录与文件夹规范](../architecture/directory-structure.md)

本目录存放**随工程落地持续更新的活文档**，与 `overview/`、`architecture/`、`design/`、`verification/`、`delivery/` 中的静态设计规格严格分离。

---

## 记录文件清单

| 文件 | 宿主嵌入路径映射 | 负责阶段 | 维护内容 |
|---|---|---|---|
| [integration.md](integration.md) | `docs/gpui-html/integration.md` | M0–M2 | 宿主 GPUI Kit 栈、旧 Servo/WebView 持有关系、旧路径基线、单页原型适配差异 |
| [dependencies.md](dependencies.md) | `docs/gpui-html/dependencies.md` | M0–M5 | 实际锁定依赖版本与来源、`anyrender`/`rquickjs` 验证、Windows MSVC 构建方式、第三方许可证与移植清单 |
| [benchmark-report.md](benchmark-report.md) | `docs/gpui-html/benchmark-report.md` | M3–M5 | Windows x64 实机配置、A–E 对照分组实测表、10 轮关闭回收曲线与未测项说明 |

---

## 填写纪律

1. **禁止虚填**：所有尚未实测或尚未锁定的单元格必须保持 `待测` / `待填` / `null`，绝不可填 `0`、设计目标值或历史观察值（例如约 1 GB 的口头观察）冒充实测成绩。
2. **可复现证据**：每项锁定版本和性能数字都必须附带对应的命令、Git 提交号、锁文件哈希或原始 JSONL/CSV 产物路径。
3. **版本同步**：依赖升级、宿主迁移或验收复测后，应在同一提交中同步更新本目录对应记录。
