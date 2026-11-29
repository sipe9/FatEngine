"""`fe shader`: GPU type header generation and ad-hoc compiles via `fe-shader`; DXC discovery for
`fe doctor` (D-005: HLSL compiled with DXC from the Windows SDK)."""

import os
from pathlib import Path

from fetools import cargo, proc
from fetools.errors import FeError
from fetools.paths import exe_name, target_root


def shader_tool_exe(root: Path) -> Path:
    return target_root(root) / "tools" / "release" / exe_name("fe-shader")


def build_shader_tool(root: Path) -> Path:
    """Builds `fe-shader` from the engine workspace (tool build, shared with `fe-cook`)."""
    cmd = [
        "cargo",
        "build",
        "--manifest-path",
        str(root / "Cargo.toml"),
        "-p",
        "fe_shader",
        "--bin",
        "fe-shader",
        "--release",
        "--target-dir",
        str(target_root(root) / "tools"),
        *cargo.locked_flag(),
    ]
    code = proc.run(cmd)
    if code != 0:
        raise FeError(f"building fe-shader failed, exit code {code}")
    return shader_tool_exe(root)


def run(root: Path, args: list[str]) -> int:
    """`fe shader <fe-shader args>` (e.g. `gen-types`, `gen-types --check`, `compile ...`)."""
    return proc.run([str(build_shader_tool(root)), *args])


def gen_types_check(root: Path) -> int:
    """0 if the generated GPU types header matches the Rust #[derive(GpuStruct)] types."""
    return run(root, ["gen-types", "--check"])


def find_dxc() -> Path | None:
    """`FE_DXC`, otherwise the newest Windows SDK `bin/<version>/x64/dxc.exe`."""
    override = os.environ.get("FE_DXC")
    if override:
        return Path(override)
    base = (
        Path(os.environ.get("PROGRAMFILES(X86)", r"C:\Program Files (x86)"))
        / "Windows Kits"
        / "10"
        / "bin"
    )
    if not base.is_dir():
        return None
    candidates = sorted(
        p / "x64" / "dxc.exe" for p in base.iterdir() if (p / "x64" / "dxc.exe").is_file()
    )
    return candidates[-1] if candidates else None


def doctor_check() -> tuple[bool, str]:
    dxc = find_dxc()
    if dxc is None:
        return False, "dxc.exe not found (install the Windows 10/11 SDK or set FE_DXC)"
    result = proc.capture([str(dxc), "--version"])
    first = result.stdout.strip().splitlines()
    if result.returncode != 0 or not first:
        return False, f"{dxc} --version failed"
    return True, first[0]
