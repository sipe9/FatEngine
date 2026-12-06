"""Subprocess helpers. Every external command goes through here so it is echoed consistently."""

import os
import shutil
import subprocess
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

from fetools.errors import FeError


class _Settings:
    # When stdout is a protocol channel (the stdio MCP broker), child processes must not write
    # to it: their stdout is sent to stderr instead.
    stdout_to_stderr = False


settings = _Settings()


def echo(cmd: Sequence[str]) -> None:
    print("» " + " ".join(cmd), file=sys.stderr, flush=True)


def _env(env_extra: Mapping[str, str] | None) -> dict[str, str]:
    env = dict(os.environ)
    if env_extra:
        env.update(env_extra)
    return env


def run(
    cmd: Sequence[str],
    *,
    cwd: Path | None = None,
    env_extra: Mapping[str, str] | None = None,
    timeout: float | None = None,
) -> int:
    """Runs a command with inherited stdio; returns its exit code."""
    require_tool(cmd[0])
    echo(cmd)
    stdout = sys.stderr.fileno() if settings.stdout_to_stderr else None
    try:
        return subprocess.run(
            list(cmd), cwd=cwd, env=_env(env_extra), check=False, timeout=timeout, stdout=stdout
        ).returncode
    except subprocess.TimeoutExpired as e:
        raise FeError(f"timed out after {timeout}s: {' '.join(cmd)}") from e


def capture(
    cmd: Sequence[str],
    *,
    cwd: Path | None = None,
    env_extra: Mapping[str, str] | None = None,
    timeout: float | None = None,
    stdin_text: str | None = None,
    single_core: bool = False,
) -> subprocess.CompletedProcess[str]:
    """Runs a command and captures its output (decoded as UTF-8). With `single_core` (Windows)
    the process runs on one CPU core from its first instruction (see [`_capture_single_core`])."""
    require_tool(cmd[0])
    echo(cmd)
    if single_core and os.name == "nt":
        return _capture_single_core(cmd, cwd, _env(env_extra), timeout, stdin_text)
    try:
        return subprocess.run(
            list(cmd),
            cwd=cwd,
            env=_env(env_extra),
            check=False,
            input=stdin_text,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as e:
        raise FeError(f"timed out after {timeout}s: {' '.join(cmd)}") from e


def _capture_single_core(
    cmd: Sequence[str],
    cwd: Path | None,
    env: dict[str, str],
    timeout: float | None,
    stdin_text: str | None,
) -> subprocess.CompletedProcess[str]:
    """`capture` on one core: the process starts suspended, gets an affinity of the lowest core
    this process may use, and only then runs. WARP's rasterizer and ray tracing spread work over
    threads in an order that changes from run to run, and GI's renders then land in one of two
    modes (FLIP 0.02 to 0.05 apart); on one core they are bit-identical (and about 5x slower)."""
    import ctypes  # noqa: PLC0415 - Windows only
    from ctypes import wintypes  # noqa: PLC0415

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    ntdll = ctypes.WinDLL("ntdll")
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel32.GetCurrentProcess.restype = wintypes.HANDLE
    kernel32.GetProcessAffinityMask.argtypes = [
        wintypes.HANDLE,
        ctypes.POINTER(ctypes.c_size_t),
        ctypes.POINTER(ctypes.c_size_t),
    ]
    kernel32.SetProcessAffinityMask.argtypes = [wintypes.HANDLE, ctypes.c_size_t]
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    ntdll.NtResumeProcess.argtypes = [wintypes.HANDLE]
    create_suspended = 0x4
    process_set_information = 0x0200
    process_suspend_resume = 0x0800

    mine = ctypes.c_size_t()
    system = ctypes.c_size_t()
    if not kernel32.GetProcessAffinityMask(
        kernel32.GetCurrentProcess(), ctypes.byref(mine), ctypes.byref(system)
    ):
        raise FeError(f"GetProcessAffinityMask failed ({ctypes.get_last_error()})")
    core = mine.value & -mine.value
    child = subprocess.Popen(
        list(cmd),
        cwd=cwd,
        env=env,
        stdin=subprocess.PIPE if stdin_text is not None else None,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        creationflags=create_suspended,
    )
    access = process_set_information | process_suspend_resume
    handle = kernel32.OpenProcess(access, False, child.pid)
    try:
        if not handle or not kernel32.SetProcessAffinityMask(handle, core):
            raise FeError(f"could not pin {cmd[0]} to one core ({ctypes.get_last_error()})")
        if ntdll.NtResumeProcess(handle) != 0:
            raise FeError(f"could not resume {cmd[0]}")
    except FeError:
        child.kill()
        child.communicate()
        raise
    finally:
        if handle:
            kernel32.CloseHandle(handle)
    try:
        stdout, stderr = child.communicate(stdin_text, timeout=timeout)
    except subprocess.TimeoutExpired as e:
        child.kill()
        child.communicate()
        raise FeError(f"timed out after {timeout}s: {' '.join(cmd)}") from e
    return subprocess.CompletedProcess(list(cmd), child.returncode, stdout, stderr)


def has_tool(name: str) -> bool:
    return Path(name).is_file() or shutil.which(name) is not None


def require_tool(name: str) -> None:
    if not has_tool(name):
        raise FeError(f"'{name}' not found on PATH (run `fe doctor`)")
