"""Inventory for the Microsoft desktop build, using the workspace lock file."""
import json
import pathlib
import subprocess

root = pathlib.Path(__file__).resolve().parent.parent
result = subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--locked",
     "--filter-platform", "x86_64-pc-windows-msvc", "--all-features"],
    cwd=root,
)
packages = [p for p in json.loads(result)["packages"] if p["source"]]
lines = [
    "# 第三方依赖与资产",
    "",
    "下表由 `python tools/notices.py` 按 Windows MSVC 工作区元数据生成，包含构建期和可选依赖。实际链接范围由各二进制的 Cargo 特性决定。",
    "版本链接指向对应发布包。许可证表达式来自发布包清单，各组件的版权归原作者所有。分发二进制时还需随包保留适用的上游版权和许可全文。",
    "",
    "本项目自行实现 GPUI 绘制适配，未移植 hui-rs 源码。六页语料和 PNG 由本项目生成。正文使用系统字体，未复制系统字体文件。Kit 的内置图标等资产仍遵循上游包内的许可。",
    "",
    "| 包 | 版本 | 声明许可 |",
    "|---|---|---|",
]
for package in sorted(packages, key=lambda p: (p['name'], p['version'])):
    name = package['name']
    version = package['version']
    license_id = package['license'] or '请核对包内许可文件'
    lines.append(f"| {name} | [{version}](https://crates.io/crates/{name}/{version}) | {license_id} |")
(root / 'THIRD_PARTY_NOTICES.md').write_text("\n".join(lines)+"\n", encoding="utf-8")
