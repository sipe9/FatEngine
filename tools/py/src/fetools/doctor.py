"""`fe doctor` and `fe setup`: toolchain checks and one-time setup."""

import os
import tomllib
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from fetools import dstorage, editor_app, gpu, proc, shader, tscheck
from fetools.errors import FeError
from fetools.tomlutil import table


@dataclass(frozen=True)
class Check:
    name: str
    required: bool
    ok: bool
    detail: str


def pinned_rust(root: Path) -> str:
    data = tomllib.loads((root / "rust-toolchain.toml").read_text(encoding="utf-8"))
    toolchain = table(data.get("toolchain"))
    channel = toolchain.get("channel") if toolchain else None
    return channel if isinstance(channel, str) else "unknown"


def _program_files_x86() -> Path:
    return Path(os.environ.get("PROGRAMFILES(X86)", r"C:\Program Files (x86)"))


def _version(cmd: list[str]) -> tuple[bool, str]:
    if not proc.has_tool(cmd[0]):
        return False, "not found on PATH"
    result = proc.capture(cmd)
    first = (result.stdout or result.stderr).strip().splitlines()
    return result.returncode == 0, first[0] if first else "no output"


def _npm() -> tuple[bool, str]:
    try:
        return _version([str(editor_app.npm()), "--version"])
    except FeError as e:
        return False, str(e)


# The Evergreen WebView2 runtime's client id (EdgeUpdate), per machine or per user.
_WEBVIEW2_CLIENT = r"Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"


def _webview2() -> tuple[bool, str]:
    import winreg  # noqa: PLC0415 - Windows only

    places = [
        (winreg.HKEY_LOCAL_MACHINE, rf"SOFTWARE\WOW6432Node\{_WEBVIEW2_CLIENT}"),
        (winreg.HKEY_LOCAL_MACHINE, rf"SOFTWARE\{_WEBVIEW2_CLIENT}"),
        (winreg.HKEY_CURRENT_USER, rf"Software\{_WEBVIEW2_CLIENT}"),
    ]
    for hive, key in places:
        try:
            with winreg.OpenKey(hive, key) as k:
                version, _ = winreg.QueryValueEx(k, "pv")
        except OSError:
            continue
        if isinstance(version, str) and version not in ("", "0.0.0.0"):
            return True, version
    return False, "not installed (https://developer.microsoft.com/microsoft-edge/webview2/)"


def _node() -> tuple[bool, str]:
    """Node runs the UI's TypeScript by stripping types, on by default from 22.18."""
    ok, detail = _version(["node", "--version"])
    if not ok:
        return ok, detail
    try:
        major, minor = (int(p) for p in detail.lstrip("v").split(".")[:2])
    except ValueError:
        return False, f"unreadable version {detail!r}"
    if (major, minor) < (22, 18):
        return False, f"{detail}: 22.18 or later runs TypeScript"
    return True, detail


def _vswhere() -> Path:
    return _program_files_x86() / "Microsoft Visual Studio" / "Installer" / "vswhere.exe"


def _msvc() -> tuple[bool, str]:
    vswhere = _vswhere()
    if not vswhere.is_file():
        return False, "vswhere.exe not found (install Visual Studio 2022 C++ build tools)"
    result = proc.capture(
        [
            str(vswhere),
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "displayName",
        ]
    )
    name = result.stdout.strip()
    return bool(name), name or "no Visual Studio with C++ x64 tools found"


def _windows_sdk() -> tuple[bool, str]:
    include = _program_files_x86() / "Windows Kits" / "10" / "Include"
    versions = sorted(p.name for p in include.glob("10.*")) if include.is_dir() else []
    return bool(versions), versions[-1] if versions else "Windows 10/11 SDK not found"


def _lfs_hooks(root: Path) -> tuple[bool, str]:
    hook = root / ".git" / "hooks" / "pre-push"
    ok = hook.is_file() and "git lfs" in hook.read_text(encoding="utf-8", errors="replace")
    return ok, "installed" if ok else "repo LFS hooks missing (run `fe setup`)"


def checks(root: Path) -> list[Check]:
    pinned = pinned_rust(root)

    def rustc() -> tuple[bool, str]:
        ok, detail = _version(["rustc", "--version"])
        if ok and pinned not in detail:
            return False, f"{detail} (rust-toolchain.toml pins {pinned})"
        return ok, detail

    table: list[tuple[str, bool, Callable[[], tuple[bool, str]]]] = [
        ("rustc (pinned)", True, rustc),
        ("cargo", True, lambda: _version(["cargo", "--version"])),
        ("uv", True, lambda: _version(["uv", "--version"])),
        ("git", True, lambda: _version(["git", "--version"])),
        ("git-lfs", True, lambda: _version(["git", "lfs", "version"])),
        ("git-lfs repo hooks", False, lambda: _lfs_hooks(root)),
        ("cargo-deny (lint; required in CI)", False, lambda: _version(["cargo-deny", "--version"])),
        ("node 22.18+ (editor UI and its tests; required in CI)", False, _node),
        ("npm (the editor UI's packages; required in CI)", False, _npm),
        (
            "tsc (editor schema check; required in CI)",
            False,
            lambda: _version([str(tscheck.tsc() or "tsc"), "--version"]),
        ),
    ]
    if os.name == "nt":
        table += [
            ("MSVC C++ build tools", True, _msvc),
            ("Windows SDK", True, _windows_sdk),
            ("DXC shader compiler (D-005)", True, shader.doctor_check),
            ("WebView2 runtime (fe-editor, D-018; required in CI)", False, _webview2),
        ]
    results: list[Check] = []
    for name, required, fn in table:
        ok, detail = fn()
        results.append(Check(name, required, ok, detail))
    # Needs a working Rust toolchain (it builds fe-gpu); not required, so GPU-less CI passes.
    if os.name == "nt" and all(c.ok for c in results if c.name in ("rustc (pinned)", "cargo")):
        ok, detail = gpu.doctor_check(root)
        results.append(Check("GPU (D-003: DX12 Ultimate + enhanced barriers)", False, ok, detail))
    return results


def doctor(root: Path) -> int:
    failed_required = False
    for check in checks(root):
        mark = "ok " if check.ok else ("ERR" if check.required else "warn")
        print(f"[{mark:4}] {check.name}: {check.detail}")
        failed_required |= check.required and not check.ok
    return 1 if failed_required else 0


def setup(root: Path) -> int:
    steps = [
        ["git", "lfs", "install", "--local"],
        ["rustup", "toolchain", "install"],
        ["uv", "sync", "--project", str(root / "tools" / "py")],
    ]
    for cmd in steps:
        code = proc.run(cmd, cwd=root)
        if code != 0:
            return code
    dstorage.ensure(root)
    return doctor(root)
