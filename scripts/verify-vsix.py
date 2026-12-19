#!/usr/bin/env python3
"""校验打包出来的 FlowSight VSIX 内容。

用法：
    python scripts/verify-vsix.py <vsix> universal        # 通用包（内置 Linux / Windows / macOS 五平台引擎）
    python scripts/verify-vsix.py <vsix> win32-x64        # 只装单个平台引擎的包

universal 模式断言：
  * 扩展宿主 out/extension.js、webview media/assets/index.js、package.json 存在；
  * linux-x64 / linux-arm64 / win32-x64 / darwin-arm64 / darwin-x64 五套引擎同时存在且非空；
  * POSIX 引擎具有显式 +x 可执行权限（拒绝 unix_mode == 0 或缺少 +x）；
  * 没有其它未声明平台的 bin 目录；
  * vsixmanifest 不带 TargetPlatform（否则只能在单一平台安装）。

单平台模式断言：
  * 本平台引擎存在，且不含其它平台的 bin 目录；
  * vsixmanifest 的 TargetPlatform 与指定平台一致。
"""

from __future__ import annotations

import re
import sys
import zipfile

BASE_REQUIRED = (
    "extension/package.json",
    "extension/out/extension.js",
    "extension/media/assets/index.js",
    "extension/media/assets/index.css",
    "extension/resources/flowsight-icon.svg",
    "extension/icon.png",
)

# 平台目录名 -> 包内引擎路径（与 extension/src/daemonClient.ts 的 resolveBinaryPath 对应）
ENGINES = {
    "linux-x64": "extension/bin/linux-x64/flowsightd",
    "linux-arm64": "extension/bin/linux-arm64/flowsightd",
    "win32-x64": "extension/bin/win32-x64/flowsightd.exe",
    "win32-arm64": "extension/bin/win32-arm64/flowsightd.exe",
    "darwin-arm64": "extension/bin/darwin-arm64/flowsightd",
    "darwin-x64": "extension/bin/darwin-x64/flowsightd",
}

# universal 通用包必含的主流跨平台引擎集合（与 .github/workflows/build.yml 矩阵保持一致）
UNIVERSAL_PLATFORMS = ("linux-x64", "linux-arm64", "win32-x64", "darwin-arm64", "darwin-x64")


def read_target_platform(zf: zipfile.ZipFile) -> str | None:
    """返回 vsixmanifest 的 TargetPlatform；缺失返回空串，读不到 manifest 返回 None。"""
    try:
        text = zf.read("extension.vsixmanifest").decode("utf-8", "replace")
    except KeyError:
        return None
    match = re.search(r'TargetPlatform="([^"]*)"', text)
    return match.group(1) if match else ""


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(
            f"usage: verify-vsix.py <vsix> <universal|{'|'.join(sorted(ENGINES))}>",
            file=sys.stderr,
        )
        return 2

    vsix, mode = argv[1], argv[2]

    if mode == "universal":
        required = BASE_REQUIRED + tuple(ENGINES[p] for p in UNIVERSAL_PLATFORMS)
        allowed = set(UNIVERSAL_PLATFORMS)
    elif mode in ENGINES:
        required = BASE_REQUIRED + (ENGINES[mode],)
        allowed = {mode}
    else:
        print(f"unknown mode {mode!r}, expected universal or one of {sorted(ENGINES)}", file=sys.stderr)
        return 2

    try:
        with zipfile.ZipFile(vsix) as zf:
            infos = {info.filename: info for info in zf.infolist()}
            names = set(infos.keys())
            target_platform = read_target_platform(zf)
    except (OSError, zipfile.BadZipFile) as exc:
        print(f"cannot read {vsix}: {exc}", file=sys.stderr)
        return 1

    missing = [item for item in required if item not in names]
    foreign = sorted(
        name
        for name in names
        if name.startswith("extension/bin/")
        and len(name.split("/")) >= 3
        and name.split("/")[2]
        and name.split("/")[2] not in allowed
    )

    print(f"VSIX: {vsix}")
    print(f"mode: {mode}")
    print(f"entries: {len(names)}")
    for item in required:
        print(f"  {'ok  ' if item in names else 'MISS'}  {item}")

    problems: list[str] = []
    if missing:
        problems.append(f"missing required entries: {missing}")
    if foreign:
        problems.append(f"unexpected platform binaries: {foreign}")
    for plat, eng_path in ENGINES.items():
        if eng_path in infos:
            info = infos[eng_path]
            if info.file_size <= 0:
                problems.append(f"daemon binary is empty (0 bytes): {eng_path}")
            if not eng_path.endswith(".exe"):
                unix_mode = (info.external_attr >> 16) & 0o777
                if unix_mode == 0 or (unix_mode & 0o111) == 0:
                    problems.append(
                        f"Unix daemon binary missing +x permission ({oct(unix_mode)}): {eng_path}"
                    )

    if target_platform is None:
        problems.append("extension.vsixmanifest not found in the package")
    elif mode == "universal":
        if target_platform:
            problems.append(f"universal package must not declare TargetPlatform, got {target_platform!r}")
    elif target_platform != mode:
        problems.append(f"TargetPlatform is {target_platform!r}, expected {mode!r}")

    print(f"TargetPlatform: {target_platform!r}")

    for problem in problems:
        print(f"::error::{problem}" if not sys.stdout.isatty() else problem, file=sys.stderr)
    if problems:
        return 1

    print("verify OK")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
