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
) -> subprocess.CompletedProcess[str]:
    """Runs a command and captures its output (decoded as UTF-8)."""
    require_tool(cmd[0])
    echo(cmd)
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


def has_tool(name: str) -> bool:
    return Path(name).is_file() or shutil.which(name) is not None


def require_tool(name: str) -> None:
    if not has_tool(name):
        raise FeError(f"'{name}' not found on PATH (run `fe doctor`)")
