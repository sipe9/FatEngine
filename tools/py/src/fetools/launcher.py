"""`fe launcher`: the logic behind the launcher window (`launcher_gui`).

Everything here is plain data and command lines, so it is unit tested without a display:
launch options and the game arguments they make, scenarios applied to options (their arguments
parsed back into toggles), the tests the window offers, saved settings and perf summaries.
"""

from __future__ import annotations

import json
import os
import sys
import tomllib
from collections.abc import Sequence
from dataclasses import asdict, dataclass, field, fields, replace
from pathlib import Path
from typing import Any, cast

from fetools.scenarios import Scenario

# The debug views, one dropdown: label -> game arguments.
DEBUG_VIEWS: dict[str, tuple[str, ...]] = {
    "off": (),
    "vgeo: clusters": ("--vgeo-debug", "clusters"),
    "vgeo: LOD levels": ("--vgeo-debug", "levels"),
    "vgeo: triangles": ("--vgeo-debug", "triangles"),
    "vgeo: raster (hw/sw)": ("--vgeo-debug", "raster"),
    "vt: mip": ("--vt-debug", "mip"),
    "vt: residency": ("--vt-debug", "residency"),
    "lights: count": ("--light-debug", "count"),
    "shadows: levels": ("--shadow-debug", "levels"),
}

TARGETS = ("editor", "standalone")
CONFIGS = ("development", "test", "shipping")
SCENE_PATHS = ("visibility", "forward")
GPUS = ("auto", "warp")
GPU_DEBUG = ("off", "layer", "gbv")
SIZES = ("1280x720", "1600x900", "1920x1080", "2560x1440")
WINDOWS = ("windowed", "borderless")


@dataclass
class LaunchOptions:
    map: str = "Maps/VGeoField"
    # `fe run --target`: editor cooks on the fly (hot reload), standalone runs the packaged build.
    target: str = "editor"
    config: str = "development"
    scene_path: str = "visibility"
    shadows: bool = True
    occlusion: bool = True
    software_raster: bool = True
    debug_view: str = "off"
    gpu: str = "auto"
    gpu_debug: str = "off"
    size: str = "1920x1080"
    window: str = "windowed"
    vsync: bool = True
    # 0 = run until closed.
    frames: int = 0
    perf_report: bool = False
    # Free-form game arguments, split on whitespace.
    extra: str = ""

    def to_json(self) -> dict[str, Any]:
        return asdict(self)

    @staticmethod
    def from_json(data: object) -> LaunchOptions:
        """Known fields of valid types; anything else keeps its default."""
        base = LaunchOptions()
        if not isinstance(data, dict):
            return base
        source = cast(dict[str, object], data)
        values: dict[str, Any] = {}
        for f in fields(LaunchOptions):
            value = source.get(f.name)
            default = getattr(base, f.name)
            if value is not None and type(value) is type(default):
                values[f.name] = value
        return replace(base, **values)


def _on_off(flag: str, on: bool) -> list[str]:
    return [] if on else [flag, "off"]


def game_args(o: LaunchOptions, perf_path: Path | None = None) -> list[str]:
    """The game's command line for `o` (defaults left out, so the line stays readable)."""
    args = ["--map", o.map]
    width, _, height = o.size.partition("x")
    args += ["--width", width, "--height", height]
    if o.window != "windowed":
        args += ["--window", o.window]
    if o.scene_path != "visibility":
        args += ["--scene-path", o.scene_path]
    args += _on_off("--shadows", o.shadows)
    args += _on_off("--occlusion", o.occlusion)
    args += _on_off("--software-raster", o.software_raster)
    args += list(DEBUG_VIEWS.get(o.debug_view, ()))
    if o.gpu != "auto":
        args += ["--gpu", o.gpu]
    if o.gpu_debug != "off":
        args += ["--gpu-debug", o.gpu_debug]
    if not o.vsync:
        args += ["--vsync", "off"]
    if o.frames > 0:
        args += ["--frames", str(o.frames)]
    if o.perf_report and perf_path is not None:
        args += ["--perf-report", str(perf_path)]
    args += o.extra.split()
    return args


def fe_command(args: Sequence[str]) -> list[str]:
    """`fe <args>` through this interpreter (not fe.exe, which a running broker may hold)."""
    return [sys.executable, "-m", "fetools", *args]


def run_command(o: LaunchOptions, perf_path: Path | None = None) -> list[str]:
    return fe_command(
        ["run", "--target", o.target, "--config", o.config, "--", *game_args(o, perf_path)]
    )


def apply_scenario(base: LaunchOptions, scenario: Scenario) -> LaunchOptions:
    """`base` with the scenario's map and its arguments set as toggles. Toggles the scenario does
    not mention go back to their defaults (so scenarios compare cleanly); window, GPU and build
    settings stay. Arguments come in flag-value pairs; those without a toggle go to `extra`."""
    defaults = LaunchOptions()
    o = replace(
        base,
        map=scenario.map,
        scene_path=defaults.scene_path,
        shadows=True,
        occlusion=True,
        software_raster=True,
        debug_view="off",
        extra="",
    )
    views = {v: label for label, v in DEBUG_VIEWS.items() if v}
    extra: list[str] = []
    args = list(scenario.args)
    i = 0
    while i < len(args):
        flag = args[i]
        value = args[i + 1] if i + 1 < len(args) else ""
        pair = (flag, value)
        if pair in views:
            o.debug_view = views[pair]
        elif flag == "--shadows":
            o.shadows = value != "off"
        elif flag == "--occlusion":
            o.occlusion = value != "off"
        elif flag == "--software-raster":
            o.software_raster = value != "off"
        elif flag == "--scene-path" and value in SCENE_PATHS:
            o.scene_path = value
        else:
            extra += [flag, value] if value else [flag]
        i += 2
    o.extra = " ".join(extra)
    return o


@dataclass(frozen=True)
class TestEntry:
    kind: str  # "golden" or "gpu"
    name: str
    detail: str = ""


def golden_tests(project_dir: Path) -> list[TestEntry]:
    """The golden image tests of a project (`Tests/golden/golden.toml`)."""
    path = project_dir / "Tests" / "golden" / "golden.toml"
    if not path.is_file():
        return []
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    out: list[TestEntry] = []
    for t in data.get("test", []):
        if isinstance(t, dict) and "name" in t:
            entry: dict[str, Any] = t  # pyright: ignore[reportUnknownVariableType]
            out.append(TestEntry("golden", str(entry["name"]), str(entry.get("map", ""))))
    return out


def gpu_tests(root: Path) -> list[TestEntry]:
    """The GPU test files (`tools/gpu_tests/tests/*.rs`) with their first doc line."""
    out: list[TestEntry] = []
    for path in sorted((root / "tools" / "gpu_tests" / "tests").glob("*.rs")):
        detail = ""
        for line in path.read_text(encoding="utf-8").splitlines():
            if line.startswith("//!"):
                detail = line.removeprefix("//!").strip()
                break
        out.append(TestEntry("gpu", path.stem, detail))
    return out


def test_command(entry: TestEntry, filter_text: str = "") -> list[str]:
    """The command running one test entry (a name filter narrows GPU tests)."""
    if entry.kind == "golden":
        return fe_command(["golden", "run", "--test", entry.name])
    cmd = ["cargo", "test", "-p", "fe_gpu_tests", "--test", entry.name]
    if filter_text.strip():
        cmd.append(filter_text.strip())
    cmd += ["--", "--nocapture"]
    return cmd


def test_env(hardware: bool) -> dict[str, str]:
    """Environment overrides for GPU tests (`FE_TEST_GPU=hardware`: the local GPU, not WARP)."""
    return {"FE_TEST_GPU": "hardware"} if hardware else {}


def settings_path() -> Path:
    base = os.environ.get("LOCALAPPDATA") or str(Path.home() / ".local" / "share")
    return Path(base) / "FatEngine" / "launcher.json"


@dataclass
class Settings:
    options: LaunchOptions = field(default_factory=LaunchOptions)
    scenario: str = ""
    test_filter: str = ""
    hardware_tests: bool = False
    # sv-ttk theme: dark or light.
    theme: str = "dark"


def load_settings(path: Path) -> Settings:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return Settings()
    if not isinstance(data, dict):
        return Settings()
    d: dict[str, Any] = data  # pyright: ignore[reportUnknownVariableType]
    return Settings(
        options=LaunchOptions.from_json(d.get("options")),
        scenario=str(d.get("scenario", "")),
        test_filter=str(d.get("test_filter", "")),
        hardware_tests=bool(d.get("hardware_tests", False)),
        theme="light" if d.get("theme") == "light" else "dark",
    )


def save_settings(path: Path, s: Settings) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    data = {
        "options": s.options.to_json(),
        "scenario": s.scenario,
        "test_filter": s.test_filter,
        "hardware_tests": s.hardware_tests,
        "theme": s.theme,
    }
    path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


def perf_summary(path: Path, top: int = 12) -> list[str]:
    """Lines summarizing a `--perf-report` file: frame times, then the slowest GPU passes."""
    data = json.loads(path.read_text(encoding="utf-8"))
    lines: list[str] = []
    cpu = data.get("cpu_frame_ms", {})
    if "median" in cpu:
        lines.append(f"CPU frame: median {cpu['median']:.2f} ms, p95 {cpu.get('p95', 0):.2f} ms")
    passes: list[tuple[str, float, float]] = []
    for name, v in data.get("gpu_pass_ms", {}).items():
        if isinstance(v, dict) and "median" in v:
            stats: dict[str, Any] = v  # pyright: ignore[reportUnknownVariableType]
            passes.append((str(name), float(stats["median"]), float(stats.get("p95", 0.0))))
    if passes:
        total = sum(p[1] for p in passes)
        lines.append(f"GPU passes: {total:.2f} ms in all (sum of medians)")
        for name, median, p95 in sorted(passes, key=lambda p: -p[1])[:top]:
            lines.append(f"  {name:<22} {median:6.3f} ms  (p95 {p95:.3f})")
    return lines
