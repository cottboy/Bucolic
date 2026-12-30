"""为当前发行平台生成第三方许可清单和安装资源。"""
from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENSE_FILE = re.compile(r"^(licen[cs]e|copying|notice|unlicense|copyright)([._-].*)?$", re.I)


def metadata(target: str) -> list[dict]:
    raw = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked",
         "--filter-platform", target],
        cwd=ROOT,
    )
    meta = json.loads(raw)
    nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
    selected = set()

    def visit(identity: str) -> None:
        if identity in selected:
            return
        selected.add(identity)
        for dep in nodes[identity]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                visit(dep["pkg"])

    visit(meta["resolve"]["root"])
    selected.remove(meta["resolve"]["root"])
    return [p for p in meta["packages"] if p["id"] in selected]


def licenses(package: dict) -> list[Path]:
    directory = Path(package["manifest_path"]).parent
    files = {f for f in directory.iterdir() if f.is_file() and LICENSE_FILE.match(f.name)}
    if package.get("license_file"):
        files.add(directory / package["license_file"])
    for sub in ("licenses", "LICENSES"):
        if (directory / sub).is_dir():
            files.update(f for f in (directory / sub).rglob("*") if f.is_file())
    return sorted(files)


def notices(path: Path, target: str) -> None:
    packages = metadata(target)
    blocks: dict[str, int] = {}
    lines = [
        f"Bucolic · {target} · 第三方软件和素材许可",
        "Bucolic 自有源代码采用 GNU GPL 第 3 版。随附的软件和图标各自保留其原有许可。",
        "此清单按当前平台构建所用的 Cargo 依赖关系生成，可能包含可选组件。",
        "每项标明名称、版本、许可和来源。相同的许可原文合并列在文末。",
        "完整依赖版本和校验值见随附源码包中的 Cargo.lock。",
        "图标包含 Lucide 和部分源自 Feather 的图标，详见 gpui-kit-assets 的 LICENSE-LUCIDE。",
        "",
    ]
    for pkg in sorted(packages, key=lambda p: (p["name"], p["version"])):
        title = f'{pkg["name"]} {pkg["version"]}'
        entries = [title, f'  {pkg.get("license") or "见许可原文"}',
                   f'  https://crates.io/crates/{pkg["name"]}/{pkg["version"]}']
        if pkg.get("repository"):
            entries.append(f'  {pkg["repository"]}')
        if pkg["authors"]:
            entries.append("  " + " / ".join(pkg["authors"]))
        for f in licenses(pkg):
            data = f.read_text(encoding="utf-8-sig", errors="replace").strip()
            if not data or "\x00" in data:
                continue
            number = blocks.setdefault(data, len(blocks) + 1)
            entries.append(f"  {f.name}   [许可 {number}]")
        lines.extend(entries + [""])
    for body, number in blocks.items():
        lines.extend(["=" * 65, f"[许可 {number}]", "", body, ""])
    path.write_text("\n".join(lines), encoding="utf-8-sig")
    print(f"整理了 {len(packages)} 个依赖项目，收录 {len(blocks)} 份不同的许可与声明。")


def escape_rtf(text: str) -> str:
    result = []
    for c in text:
        if c == "\n":
            result.append("\\par\n")
        elif c in "\\{}":
            result.append("\\" + c)
        elif ord(c) < 128:
            result.append(c)
        else:
            raw = c.encode("utf-16-le")
            for pos in range(0, len(raw), 2):
                result.append("\\u" + str(int.from_bytes(raw[pos:pos+2], "little", signed=True)) + "?")
    return "".join(result)


def installer_assets(folder: Path) -> None:
    from PIL import Image, ImageDraw

    folder.mkdir(parents=True, exist_ok=True)
    intro = "Bucolic 免费开源，使用 GNU GPL 第 3 版许可证。\n" \
            "安装只面向当前用户。可在下一步选择是否添加桌面快捷方式和文件管理器右键菜单。\n\n"
    full = (ROOT / "LICENSE").read_text(encoding="utf-8")
    rtf = (r"{\rtf1\ansi\ansicpg936\deff0{\fonttbl{\f0\fnil\fcharset134 Microsoft YaHei UI;}}"
           r"\viewkind4\uc1\pard\f0\fs19 " + escape_rtf(intro + full) + "}")
    (folder / "license.rtf").write_text(rtf, encoding="ascii")

    # Windows 安装向导在位图上叠加本地化文字，右侧应预留为纯白。
    logo = Image.open(ROOT / "assets" / "bucolic.ico").convert("RGBA")
    for name, width, height, x, y, side in (
        ("banner", 493, 58, 441, 9, 39),
        ("welcome", 493, 312, 43, 64, 87),
    ):
        scale = 4
        bitmap = Image.new("RGB", (width * scale, height * scale), "white")
        draw = ImageDraw.Draw(bitmap)
        if name == "welcome":
            draw.rectangle((0, 0, 170 * scale, height * scale), "#ebf8f3")
            for dy, color in [(214, "#c6ede0"), (237, "#75d2b4"), (266, "#168d76")]:
                draw.ellipse((-140 * scale, dy * scale, 140 * scale, (dy + 160) * scale), fill=color)
                draw.ellipse((70 * scale, (dy - 27) * scale, 338 * scale, (dy + 225) * scale), fill=color)
            draw.rectangle((170 * scale, 0, width * scale, height * scale), "white")
        else:
            draw.line((0, 57 * scale, width * scale, 57 * scale), fill="#cde5df", width=scale)
        icon = logo.resize((side * scale, side * scale), Image.Resampling.LANCZOS)
        bitmap.paste(icon, (x * scale, y * scale), icon)
        bitmap.resize((width, height), Image.Resampling.LANCZOS).save(folder / f"{name}.bmp")


if __name__ == "__main__":
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    notices(out / "第三方许可.txt", "x86_64-pc-windows-msvc")
    if len(sys.argv) > 2:
        installer_assets(Path(sys.argv[2]))
