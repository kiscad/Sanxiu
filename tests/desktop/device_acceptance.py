#!/usr/bin/env python3
"""Gather per-launch evidence without touching the library, clipboard or input method."""

import argparse
import ctypes
import datetime
import hashlib
import json
import os
import platform
import plistlib
import re
import subprocess
import sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "apps/writer/packaging"))
from candidate import digest, parse_version, require
from mac_bundle import identity as bundle_identity


def system():
    if sys.platform == "darwin":
        return "macos"
    if sys.platform == "linux":
        for line in Path("/etc/os-release").read_text().splitlines():
            if line.startswith("ID="):
                return line[3:].strip('"').lower()
    return "other"


def omarchy_version():
    # Match bin/omarchy-version without running a script from the user's PATH.
    root = Path(os.environ.get("OMARCHY_PATH", Path.home() / ".local/share/omarchy"))
    if not root.is_absolute() or not (root / "bin/omarchy-version").is_file():
        return None
    with (root / "version").open(encoding="ascii") as stream:
        version = stream.read(65).strip()
    require(
        re.fullmatch(r"[0-9]+[.][0-9]+[.][0-9]+", version),
        "Cannot identify Omarchy version",
    )
    return version


def platform_record():
    os_id = system()
    if os_id == "macos":
        translated = subprocess.check_output(
            ["/usr/sbin/sysctl", "-in", "sysctl.proc_translated"],
            text=True,
            timeout=8,
        ).strip()
        require(
            translated in ("", "0"),
            "Use native Python and a native terminal without Rosetta",
        )
    return {
        "system": os_id,
        "arch": platform.machine(),
        "omarchy_version": omarchy_version() if os_id in {"arch", "omarchy"} else None,
    }


def verify_platform(record, expected, target):
    os_id, cpu = record["system"], record["arch"]
    version = record["omarchy_version"]
    if expected == "macos":
        require(os_id == "macos" and cpu in {"arm64", "x86_64"}, "Expected a native Mac")
        triple = ("aarch64" if cpu == "arm64" else "x86_64") + "-apple-darwin"
    else:
        if expected == "omarchy":
            require(
                os_id in {"arch", "omarchy"}
                and isinstance(version, str)
                and re.fullmatch(r"[0-9]+[.][0-9]+[.][0-9]+", version),
                "Expected an installed Omarchy environment",
            )
        else:
            require(expected == os_id == "ubuntu", "Expected an Ubuntu host")
        require(cpu in {"x86_64", "aarch64"}, "Unsupported Linux architecture")
        triple = cpu + "-unknown-linux-gnu"
    require(target == triple, "Operating system or CPU does not match build target")

COMMON = {
    "physical": "确认是实体目标机，应用使用真实 GPU，记录渲染器和验证方法",
    "composition": "正文、搜索、脚注和表格分别预编辑中文，空格提交一次，Esc 取消不入库",
    "candidate": "候选窗跟随光标，跨段、移动窗口及到达屏幕边缘后仍可见可选",
    "clipboard": "跨应用粘贴中文、混合文字和截图，撤销后重做，重开检查图片",
    "files": "用系统文件选择框打开带空格及中文的图片和文件，再取消一次",
    "shortcuts": "验证系统热键、切换输入法、保存、命令面板和自定义按键无误触",
    "split": "平铺及低高度窗口检查偏好、同步和导出，滚动到确认和取消按钮",
    "screens": "跨不同缩放的显示器移动窗口，检查候选框、文字与鼠标命中位置",
    "resume": "输入后睡眠唤醒，切回继续编辑、保存并重开，核对最后一段和附件",
    "offline": "测试仓库离线时尝试退出，取消后继续写作，仅存本机离开并重开核对",
    "identity": "从界面诊断核对构建标识、环境和目标，核对终端及桌面使用同一测试库",
}
EXTRA = {
    "omarchy": {
        "omarchy": "记录 Omarchy、Hyprland、显卡驱动和 Fcitx5 版本",
        "125": "125% 下检查候选窗、图标、菜单和鼠标命中",
        "150": "150% 下检查候选窗、图标、菜单和鼠标命中",
        "200": "200% 下检查候选窗、图标、菜单和鼠标命中",
    },
    "mac": {
        "fonts": "用系统中文输入法输入中英文，检查字体列表和中英回退",
        "retina": "Retina 与分屏下核验光标、图片和边界处菜单",
        "trackpad": "触控板双指滚动、惯性滚动、选择及拖放后检查内容",
        "close": "分别用红点、⌘W、⌘Q 在刚输入中文后关闭，验证 Dock 重开和末段恢复",
        "menu": "中英文菜单切换、编辑菜单和键位更改后核对实际动作",
    },
}
ENTRIES = {"omarchy": ("terminal", "launcher"), "mac": ("terminal", "finder")}


def run(*args):
    env = {k: v for k, v in os.environ.items() if k != "SANXIU_PROFILE"}
    return subprocess.check_output(args, text=True, timeout=12, env=env).strip()


def process_record(pid, directory):
    # Bind observations to a single test directory and OS boot without sharing
    # its path, a persistent machine identifier, a process list or raw PIDs.
    boot = (
        run("/usr/sbin/sysctl", "-n", "kern.bootsessionuuid")
        if sys.platform == "darwin"
        else Path("/proc/sys/kernel/random/boot_id").read_text().strip()
    )
    require(boot, "Missing boot session")
    info = directory.stat()
    scope = (boot, os.getuid(), str(directory.resolve()), info.st_dev, info.st_ino)
    session = hashlib.sha256(repr(scope).encode()).hexdigest()[:32]
    # PID reuse during one boot may require a fresh run, but never count an
    # unchanged process under two entry labels.
    launch = hashlib.sha256(f"{session}:{pid}".encode()).hexdigest()[:32]
    return {"session": session, "launch": launch}


def hyprland(pid, clients, monitors):
    # Do not retain arbitrary window titles, workspace names or monitor serials.
    windows = [
        row for row in clients if row.get("pid") == pid and row.get("mapped") is True
    ]
    require(len(windows) == 1, "Identify the single mapped Sanxiu window by PID")
    window = windows[0]
    x = window.get("xwayland")
    require(type(x) is bool, "No compositor backend evidence")
    require(type(window.get("monitor")) is int, "Missing window monitor")
    current = next(
        (row for row in monitors if row.get("id") == window.get("monitor")), None
    )
    require(
        current is not None and current.get("scale", 0) > 0, "No current display scale"
    )
    return {
        "backend": "XWayland" if x else "Wayland",
        "scale": current["scale"],
        "displays": len(monitors),
        "logical_size": window.get("size"),
    }


def linux(pid, writer, meta):
    require(platform.system() == "Linux", "Expected a native Linux candidate")
    require(
        os.path.samefile(f"/proc/{pid}/exe", writer),
        "Running process and CLI are different",
    )
    require(os.environ.get("HYPRLAND_INSTANCE_SIGNATURE"), "No Hyprland instance")
    result = hyprland(
        pid,
        json.loads(run("hyprctl", "-j", "clients")),
        json.loads(run("hyprctl", "-j", "monitors")),
    )
    # Open render devices are useful corroboration, not proof of the active renderer.
    count = 0
    for fd in Path(f"/proc/{pid}/fd").iterdir():
        try:
            if str(fd.readlink()).startswith(("/dev/dri/renderD", "/dev/nvidia")):
                count += 1
        except FileNotFoundError:
            continue
    result["open_gpu_handles"] = count
    return result


def mac(pid, writer, meta):
    require(platform.system() == "Darwin", "Expected a native Mac candidate")
    buf = ctypes.create_string_buffer(4096)
    proc = ctypes.CDLL("/usr/lib/libproc.dylib")
    proc.proc_pidpath.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32]
    proc.proc_pidpath.restype = ctypes.c_int
    require(
        proc.proc_pidpath(pid, buf, len(buf)) > 0
        and os.path.samefile(os.fsdecode(buf.value), writer),
        "Running process and CLI are different",
    )
    verify_bundle(writer, meta)
    return {"backend": "AppKit", "bundle_verified": True}


def verify_bundle(writer, meta):
    app = writer.parent.parent.parent
    require(
        app.suffix == ".app" and writer == app / "Contents/MacOS/writer",
        "Use the bundle CLI",
    )
    run("/usr/bin/codesign", "--verify", "--strict", app)
    with (app / "Contents/Info.plist").open("rb") as plist:
        info = plistlib.load(plist)
    require(
        isinstance(info, dict)
        and all(info.get(k) == value for k, value in bundle_identity(meta).items()),
        "App metadata and writer version are different",
    )


def capture(writer, pid, entry, directory):
    target = "mac" if platform.system() == "Darwin" else "omarchy"
    require(entry in ENTRIES[target], "Use the native entry type")
    require(0 < pid < 2**31, "Invalid PID")
    writer = writer.resolve(strict=True)
    before = digest(writer)
    meta = parse_version(run(writer, "--version"))
    host = platform_record()
    verify_platform(host, "macos" if target == "mac" else "omarchy", meta["target"])
    process = process_record(pid, directory)
    details = (mac if target == "mac" else linux)(pid, writer, meta)
    require(before == digest(writer), "Binary changed during capture")
    checks = {**COMMON, **EXTRA[target]}
    return {
        "format": 2,
        "host": host,
        **process,
        "target": target,
        "entry": entry,
        "captured_at": datetime.datetime.now().astimezone().isoformat(),
        "os": platform.mac_ver()[0] if target == "mac" else platform.release(),
        "binary": before,
        "version": meta,
        "display": details,
        "checks": {
            name: {"task": task, "result": "pending", "evidence": ""}
            for name, task in checks.items()
        },
    }


def compare(reports):
    require(len(reports) >= 2, "Supply both launch paths")
    target = reports[0]["target"]
    require(target in ENTRIES, "Unknown target")
    processes, captured = {}, set()
    for report in reports:
        require(
            report["format"] == 2 and report["target"] == target,
            "Mixed targets or obsolete report",
        )
        entry = report["entry"]
        require(entry in ENTRIES[target], "Unknown launch path")
        require(
            all(
                re.fullmatch("[a-f0-9]{32}", report[field])
                for field in ("session", "launch")
            )
            and all(
                report[field] == reports[0][field] for field in ("session", "host", "os")
            ),
            "Mixed devices, boots or trial directories",
        )
        require(
            processes.setdefault(report["launch"], entry) == entry,
            "One process cannot prove both launch paths",
        )
        when = datetime.datetime.fromisoformat(report["captured_at"])
        require(
            when.tzinfo is not None and when not in captured,
            "Invalid or repeated capture time",
        )
        captured.add(when)
        meta = report["version"]
        expected = parse_version(
            "Sanxiu {version} · {profile} · {target} · release\nsource {source}\nbuild {build} · {compiler}\n{formats}".format(
                **meta
            )
        )
        require(
            meta == expected and re.fullmatch("[a-f0-9]{64}", report["binary"]),
            "Invalid build metadata",
        )
        verify_platform(
            report["host"], "macos" if target == "mac" else "omarchy", meta["target"]
        )
        if target == "mac":
            require(
                report["display"].get("bundle_verified") is True,
                "Missing bundle verification",
            )
        for name, task in {**COMMON, **EXTRA[target]}.items():
            check = report["checks"][name]
            require(
                check["task"] == task
                and isinstance(check["evidence"], str)
                and check["result"] in ("pending", "pass"),
                f"Failed or invalid check · {entry}/{name}",
            )
        require(
            report["binary"] == reports[0]["binary"]
            and report["version"] == reports[0]["version"],
            "Different candidates",
        )
        require(
            report["display"]["backend"] == ("AppKit" if target == "mac" else "Wayland"),
            "Keep XWayland observations separate from native results",
        )
    require({r["entry"] for r in reports} == set(ENTRIES[target]), "Missing launch path")
    if target == "omarchy":
        scales = {r["display"].get("scale") for r in reports}
        require(
            {1.25, 1.5, 2.0} <= scales,
            "Collect native 125%, 150% and 200% observations",
        )
        require(
            any(r["display"]["displays"] > 1 for r in reports),
            "No multi-display capture",
        )
    missing = []
    for name in {**COMMON, **EXTRA[target]}:
        for entry in ENTRIES[target]:
            rows = [r for r in reports if r["entry"] == entry]
            if name in {"125", "150", "200"}:
                # One capture per factor, with evidence attached to that exact scale.
                rows = [r for r in reports if r["display"]["scale"] == int(name) / 100]
            results = [r["checks"][name] for r in rows]
            if not any(
                row["result"] == "pass" and row["evidence"].strip() for row in results
            ):
                label = "scale" if name in {"125", "150", "200"} else entry
                missing.append(f"{label}/{name}")
            if name in {"125", "150", "200"}:
                break
    require(not missing, "Pending, failed or undocumented checks · " + ", ".join(missing))
    return target


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    snap = actions.add_parser("capture")
    snap.add_argument(
        "--writer",
        type=Path,
        required=True,
        help="Verified local release binary or its installed CLI link",
    )
    snap.add_argument("--pid", type=int, required=True)
    snap.add_argument(
        "--entry", choices=("terminal", "finder", "launcher"), required=True
    )
    snap.add_argument("output", type=Path)
    actions.add_parser("check").add_argument("reports", type=Path, nargs="+")
    args = parser.parse_args()
    if args.action == "capture":
        data = capture(args.writer, args.pid, args.entry, args.output.parent)
        fd = os.open(args.output, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        with os.fdopen(fd, "w") as file:
            json.dump(data, file, ensure_ascii=False, indent=2)
            file.write("\n")
        print("Captured launch metadata only. All device checks are pending.")
    else:
        target = compare([json.loads(path.read_text()) for path in args.reports])
        print(target, "· matching native launch records and complete manual evidence")


if __name__ == "__main__":
    try:
        main()
    except (
        OSError,
        plistlib.InvalidFileException,
        ValueError,
        KeyError,
        TypeError,
        subprocess.SubprocessError,
    ) as error:
        sys.exit(f"Device evidence incomplete · {error}")
