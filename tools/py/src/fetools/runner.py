"""Launching game executables for tests and checking their outcome."""

import re
import shutil
import time
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path

from fetools import proc

# Must match fe_game::exit_code.
EXIT_OK = 0
EXIT_USAGE = 2  # also "feature not in this build" (e.g. automation flags in shipping)
EXIT_DATA = 3
EXIT_CONFIG = 4


@dataclass(frozen=True)
class RunResult:
    returncode: int
    stdout: str
    stderr: str
    seconds: float

    @property
    def output(self) -> str:
        return self.stdout + self.stderr


def run_game(exe: Path, args: Sequence[str], *, cwd: Path, timeout: float = 120.0) -> RunResult:
    start = time.monotonic()
    result = proc.capture([str(exe), *args], cwd=cwd, timeout=timeout)
    return RunResult(result.returncode, result.stdout, result.stderr, time.monotonic() - start)


_MAP_LOADED = re.compile(r"map loaded (map=\S+ guid=\S+ clear_color=\[[^\]]*\])")


def map_signature(output: str) -> str | None:
    """The fields of the game's 'map loaded' log line, used to compare run modes (parity)."""
    match = _MAP_LOADED.search(output)
    return match[1] if match else None


def tree_bytes(root: Path) -> dict[str, bytes]:
    """All files under `root` by relative path, for byte-identical comparisons."""
    return {
        p.relative_to(root).as_posix(): p.read_bytes()
        for p in sorted(root.rglob("*"))
        if p.is_file()
    }


def png_size(path: Path) -> tuple[int, int] | None:
    """(width, height) of a PNG file from its IHDR chunk, or None if it is not a PNG."""
    try:
        head = path.read_bytes()[:24]
    except OSError:
        return None
    if len(head) < 24 or head[:8] != b"\x89PNG\r\n\x1a\n" or head[12:16] != b"IHDR":
        return None
    return int.from_bytes(head[16:20], "big"), int.from_bytes(head[20:24], "big")


def isolated_copy(staged: Path, scratch: Path) -> Path:
    """Copies a staged build to a scratch directory outside the repo."""
    dest = scratch / staged.name
    shutil.copytree(staged, dest)
    return dest


def clean_exit_problems(result: RunResult, *, ticks: int, expect_logs: bool) -> list[str]:
    """Problems with a run that was expected to exit cleanly after `ticks` ticks."""
    problems: list[str] = []
    if result.returncode != EXIT_OK:
        problems.append(f"exit code {result.returncode}, expected {EXIT_OK}")
    if " ERROR " in result.output or result.output.startswith("ERROR"):
        problems.append("errors in log output")
    if expect_logs and f"shutdown complete ticks={ticks}" not in result.output:
        problems.append(f"missing 'shutdown complete ticks={ticks}' log line")
    if not expect_logs and result.stdout.strip():
        problems.append("unexpected stdout output from a build that should log errors only")
    return problems


def failure_problems(result: RunResult, *, exit_code: int, needle: str) -> list[str]:
    """Problems with a run that was expected to fail cleanly with `exit_code`."""
    problems: list[str] = []
    if result.returncode != exit_code:
        problems.append(f"exit code {result.returncode}, expected {exit_code}")
    if needle not in result.output:
        problems.append(f"expected '{needle}' in output")
    if "panicked" in result.output:
        problems.append("process panicked instead of failing cleanly")
    return problems
