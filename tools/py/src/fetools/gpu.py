"""`fe gpu` and the doctor's GPU check: drives the `fe-gpu` report tool (D-003 baseline)."""

import json
from pathlib import Path
from typing import Any, cast

from fetools import cargo, proc
from fetools.errors import FeError
from fetools.paths import exe_name, target_root


def gpu_tool_exe(root: Path) -> Path:
    return target_root(root) / "tools" / "release" / exe_name("fe-gpu")


def build_gpu_tool(root: Path) -> Path:
    """Builds `fe-gpu` from the engine workspace (tool build, shared with `fe-cook`)."""
    cmd = [
        "cargo",
        "build",
        "--manifest-path",
        str(root / "Cargo.toml"),
        "-p",
        "fe_gpu_tool",
        "--bin",
        "fe-gpu",
        "--release",
        "--target-dir",
        str(target_root(root) / "tools"),
        *cargo.locked_flag(),
    ]
    result = proc.capture(cmd)
    if result.returncode != 0:
        raise FeError(f"building fe-gpu failed, exit code {result.returncode}:\n{result.stderr}")
    return gpu_tool_exe(root)


def report(root: Path, extra: list[str]) -> int:
    """`fe gpu [-- fe-gpu args]`: prints the adapter report; exit 0 if a usable GPU exists."""
    exe = build_gpu_tool(root)
    return proc.run([str(exe), *extra])


def summary(data: dict[str, Any]) -> tuple[bool, str]:
    """(ok, one line) from `fe-gpu --json` output."""
    device = cast("dict[str, Any]", data.get("device") or {})
    if "error" in device:
        return False, str(device["error"]).splitlines()[0]
    adapter = cast("dict[str, Any]", device.get("adapter") or {})
    caps = cast("dict[str, Any]", device.get("capabilities") or {})
    name = adapter.get("name", "unknown adapter")
    driver = adapter.get("driver_version") or "unknown"
    line = (
        f"{name} (driver {driver}): FL {caps.get('feature_level')}, "
        f"SM {caps.get('shader_model')}, DXR {caps.get('raytracing_tier')}"
    )
    return bool(device.get("meets_baseline")), line


def doctor_check(root: Path) -> tuple[bool, str]:
    """GPU check for `fe doctor` (builds `fe-gpu` on first use)."""
    try:
        exe = build_gpu_tool(root)
    except FeError as e:
        return False, str(e).splitlines()[0]
    result = proc.capture([str(exe), "--json"])
    try:
        data = cast("dict[str, Any]", json.loads(result.stdout))
    except json.JSONDecodeError:
        return False, (result.stderr or result.stdout).strip() or "fe-gpu produced no report"
    ok, line = summary(data)
    if not ok:
        line += " — see `fe gpu` (CI without a GPU uses FE_GPU=warp)"
    return ok, line
