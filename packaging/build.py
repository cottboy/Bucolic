"""在 macOS 或 Linux 上构建本机发行包。"""
from __future__ import annotations

import hashlib
import lzma
from pathlib import Path
import plistlib
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

from prepare import ROOT, notices

DIST = ROOT / "dist"


def run(*args: str | Path) -> None:
    subprocess.run(args, check=True, cwd=ROOT)


def copy_program(source: Path, dest: Path) -> None:
    shutil.copyfile(source, dest)
    dest.chmod(0o755)


def plist(path: Path, data: dict) -> None:
    with path.open("wb") as f:
        plistlib.dump(data, f)


def finder_action(folder: Path, label: str, flag: str) -> None:
    """将两个可选的访达快速操作放进磁盘映像，由用户选择安装。"""
    name = f"Bucolic {label}"
    contents = folder / f"{name}.workflow" / "Contents"
    contents.mkdir(parents=True)
    plist(contents / "Info.plist", {
        "CFBundleIdentifier": f"org.bucolic.{flag}",
        "NSServices": [{
            "NSMenuItem": {"default": name},
            "NSMessage": "runWorkflowAsService", "NSPortName": name,
            "NSSendFileTypes": ["public.item"],
            "NSRequiredContext": {"NSApplicationIdentifier": "com.apple.finder"},
        }],
    })
    script = f'''[ "$#" -eq 1 ] || exit 1
exec /Applications/Bucolic.app/Contents/MacOS/Bucolic --{flag} "$1"'''
    action = {
        "AMActionVersion": "2.0.3", "AMApplication": ["Automator"],
        "AMActionName": "运行 Shell 脚本", "ActionBundlePath":
        "/System/Library/Automator/Run Shell Script.action",
        "ActionName": "运行 Shell 脚本", "BundleIdentifier": "com.apple.RunShellScript",
        "AMAccepts": {"Container": "List", "Optional": True, "Types": ["com.apple.cocoa.string"]},
        "AMProvides": {"Container": "List", "Types": ["com.apple.cocoa.string"]},
        "ActionParameters": {"COMMAND_STRING": script, "CheckedForUserDefaultShell": True,
                             "inputMethod": 1, "shell": "/bin/sh", "source": ""},
        "Class Name": "RunShellScriptAction", "isViewVisible": True,
    }
    plist(contents / "document.wflow", {
        "AMApplicationBuild": "523", "AMApplicationVersion": "2.10",
        "AMDocumentVersion": "2", "actions": [{"action": action, "isViewVisible": True}],
        "connectors": {}, "workflowMetaData": {
            "workflowTypeIdentifier": "com.apple.Automator.servicesMenu",
            "serviceInputTypeIdentifier": "com.apple.Automator.fileSystemObject",
            "serviceOutputTypeIdentifier": "com.apple.Automator.nothing",
            "serviceApplicationBundleID": "com.apple.finder",
            "serviceApplicationPath": "/System/Library/CoreServices/Finder.app",
            "serviceProcessesInput": 0,
        },
    })


def macos(folder: Path, program: Path, version: str, dest: Path) -> None:
    from PIL import Image

    app = folder / "Bucolic.app"
    contents = app / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "Resources").mkdir()
    copy_program(program, contents / "MacOS/Bucolic")
    Image.open(ROOT / "assets/bucolic.ico").convert("RGBA").save(contents / "Resources/Bucolic.icns")
    plist(contents / "Info.plist", {
        "CFBundleName": "Bucolic", "CFBundleDisplayName": "Bucolic",
        "CFBundleExecutable": "Bucolic", "CFBundleIdentifier": "org.bucolic.desktop",
        "CFBundleIconFile": "Bucolic.icns", "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version, "CFBundleVersion": version,
        "NSHighResolutionCapable": True, "CFBundleDevelopmentRegion": "zh_CN",
        "NSUSBUsageDescription": "读取和写入您选择的便携设备文件。",
    })
    run("codesign", "--force", "--sign", "-", app)
    run("codesign", "--verify", "--strict", app)
    finder_action(folder, "选作左侧", "mark-left")
    finder_action(folder, "与左侧比较", "compare-right")
    (folder / "应用程序").symlink_to("/Applications")
    run("hdiutil", "create", "-quiet", "-ov", "-volname", "Bucolic", "-srcfolder", folder,
        "-format", "ULMO", dest)
    run("hdiutil", "verify", dest)


def linux(folder: Path, program: Path, dest: Path) -> None:
    copy_program(program, folder / "Bucolic")
    copy_program(ROOT / "packaging/install-linux.sh", folder / "安装到当前用户.sh")
    shutil.copyfile(ROOT / "assets/bucolic.svg", folder / "bucolic.svg")
    # 整包一起压缩，让桌面版和命令行版共用的内容只占一份空间。
    with tarfile.open(dest, "w:xz", preset=9 | lzma.PRESET_EXTREME) as tar:
        for file in sorted(folder.iterdir()):
            entry = tar.gettarinfo(str(file), arcname=f"Bucolic/{file.name}")
            entry.uid = entry.gid = 0
            entry.uname = entry.gname = ""
            entry.mode = 0o755 if file.name in ("Bucolic", "bucolic-cli", "安装到当前用户.sh") else 0o644
            with file.open("rb") as src:
                tar.addfile(entry, src)
    with tarfile.open(dest, "r:xz") as tar:
        for item in tar:
            with tar.extractfile(item) as stream:
                original = folder / Path(item.name).name
                if hashlib.file_digest(stream, "sha256").digest() != sha256(original):
                    raise ValueError(f"压缩校验失败，{item.name}")


def sha256(path: Path) -> bytes:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").digest()


def package(target: str, binaries: Path) -> None:
    apple = target.endswith("-apple-darwin")
    if not apple and not target.endswith("-linux-gnu"):
        raise ValueError(f"没有为 {target} 定义打包方式")
    arch = {"aarch64": "arm64", "x86_64": "x64"}[target.split("-")[0]]
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    system, suffix = ("macOS", "dmg") if apple else ("Linux", "tar.xz")
    DIST.mkdir(exist_ok=True)
    name = f"Bucolic-{system}-{arch}.{suffix}"
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as temp:
        folder = Path(temp) / "Bucolic"
        folder.mkdir()
        copy_program(binaries / "bucolic-cli", folder / "bucolic-cli")
        for path in (ROOT / "LICENSE", ROOT / "docs/使用说明.html"):
            shutil.copyfile(path, folder / path.name)
        notices(folder / "第三方许可.txt", target)
        out = Path(temp) / name
        if apple:
            macos(folder, binaries / "bucolic-desktop", version, out)
        else:
            linux(folder, binaries / "bucolic-desktop", out)
        out.replace(DIST / name)
    checksum = sha256(DIST / name).hex()
    (DIST / f"{name}.sha256").write_text(f"{checksum}  {name}\n", encoding="utf-8")
    print(f"{name}，{(DIST / name).stat().st_size:,} 字节")


if __name__ == "__main__":
    host = subprocess.check_output(["rustc", "--print", "host-tuple"], cwd=ROOT, text=True).strip()
    if not host.endswith(("-apple-darwin", "-linux-gnu")):
        raise SystemExit("请在 macOS 或 Linux 上运行本脚本。Windows 请使用 build.ps1。")
    cargo = ["cargo", "build", "--locked", "--release", "--bins", "--target", host,
             "--target-dir", "target/portable"]
    run(*cargo)
    build = ROOT / "target/portable" / host / "release"
    run(build / "bucolic-cli", "--help")
    package(host, build)
