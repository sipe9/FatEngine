"""Launching game executables for tests and checking their outcome."""

import os
import re
import shutil
import subprocess
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

from fetools import proc
from fetools.errors import FeError
from fetools.mcpclient import Discovery

# Must match fe_game::exit_code.
EXIT_OK = 0
EXIT_USAGE = 2  # also "feature not in this build" (e.g. automation flags in shipping)
EXIT_DATA = 3
EXIT_CONFIG = 4
EXIT_ENVIRONMENT = 5  # e.g. no GPU meets the hardware baseline
EXIT_PLATFORM = 6
EXIT_CRASH = 7  # a panic escaped the run; a crash report was written
EXIT_REPLAY_MISMATCH = 8


@dataclass(frozen=True)
class RunResult:
    returncode: int
    stdout: str
    stderr: str
    seconds: float

    @property
    def output(self) -> str:
        return self.stdout + self.stderr


def run_game(
    exe: Path,
    args: Sequence[str],
    *,
    cwd: Path,
    timeout: float = 120.0,
    single_core: bool = False,
) -> RunResult:
    """Runs the game and captures its output; `single_core` pins it to one CPU core (Windows,
    `proc.capture`), which makes WARP's GI renders deterministic."""
    start = time.monotonic()
    result = proc.capture([str(exe), *args], cwd=cwd, timeout=timeout, single_core=single_core)
    return RunResult(result.returncode, result.stdout, result.stderr, time.monotonic() - start)


_MAP_LOADED = re.compile(r"map loaded (map=\S+ guid=\S+ clear_color=\[[^\]]*\])")


def map_signature(output: str) -> str | None:
    """The fields of the game's 'map loaded' log line, used to compare run modes (parity)."""
    match = _MAP_LOADED.search(output)
    return match[1] if match else None


# Values may be quoted (tracing quotes `&str` fields that are not logged with `%`).
_SHADER_LOADED = re.compile(
    r'shader library loaded name="?([^"\s]+)"? entries="?(\d+)"? digest="?([0-9a-f]+)"?'
)


def shader_signatures(output: str) -> list[str]:
    """`name:entries:digest` of every shader library the game loaded (sorted)."""
    return sorted(f"{m[1]}:{m[2]}:{m[3]}" for m in _SHADER_LOADED.finditer(output))


def content_signature(output: str) -> str | None:
    """Startup map plus every loaded shader library: equal across run modes when cook-on-the-fly
    and the packaged cook produce the same content (parity)."""
    map_sig = map_signature(output)
    if map_sig is None:
        return None
    return f"{map_sig}; shaders: {', '.join(shader_signatures(output))}"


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


@dataclass
class AgentProcess:
    """A game started with `--agent`, plus its discovery info."""

    process: subprocess.Popen[bytes]
    discovery: Discovery
    discovery_path: Path
    log_path: Path

    def output(self) -> str:
        return self.log_path.read_text(encoding="utf-8", errors="replace")

    def wait(self, timeout: float) -> RunResult:
        start = time.monotonic()
        try:
            code = self.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            raise FeError(f"game did not exit within {timeout}s") from None
        return RunResult(code, self.output(), "", time.monotonic() - start)

    def kill(self) -> None:
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()


def launch_agent(
    exe: Path,
    args: Sequence[str],
    *,
    cwd: Path,
    discovery_path: Path,
    log_path: Path,
    timeout: float = 60.0,
    env_extra: Mapping[str, str] | None = None,
) -> AgentProcess:
    """Starts `exe` with the MCP agent server and waits for its discovery file."""
    cmd = [str(exe), *args, "--agent", "--agent-file", str(discovery_path)]
    # A file left by an earlier run that died would be mistaken for the new instance's.
    discovery_path.unlink(missing_ok=True)
    proc.echo(cmd)
    log = log_path.open("wb")
    env = {**os.environ, **env_extra} if env_extra else None
    process = subprocess.Popen(cmd, cwd=cwd, stdout=log, stderr=subprocess.STDOUT, env=env)
    log.close()  # the child keeps its own handle
    deadline = time.monotonic() + timeout
    while not discovery_path.is_file():
        if process.poll() is not None:
            text = log_path.read_text(encoding="utf-8", errors="replace")
            raise FeError(
                f"game exited ({process.returncode}) before the agent server started:\n{text}"
            )
        if time.monotonic() > deadline:
            process.kill()
            process.wait()
            raise FeError(f"agent server did not start within {timeout}s")
        time.sleep(0.05)
    return AgentProcess(process, Discovery.load(discovery_path), discovery_path, log_path)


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


_GPU_SHUTDOWN = re.compile(r"gpu shutdown validation_errors=(\d+)")


def gpu_problems(output: str) -> list[str]:
    """Problems with a run that should have brought up the GPU and used it without errors."""
    problems: list[str] = []
    if "gpu ready" not in output:
        problems.append("no 'gpu ready' log line (GPU device not created)")
    match = _GPU_SHUTDOWN.search(output)
    if match is None:
        problems.append("no 'gpu shutdown' log line")
    elif match[1] != "0":
        problems.append(f"{match[1]} GPU validation errors")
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
