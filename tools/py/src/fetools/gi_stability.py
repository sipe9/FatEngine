"""`fe gi-stability run`: the temporal instability metric along fixed camera paths (GI v2 step 0,
`docs/research/gi-v2-design.md`, requirement R3).

For each demo in the project's `Tests/stability/stability.toml`, a packaged development build
renders each of the demo's camera paths twice on the machine's GPU:

- with probe GI (the map's own settings), and
- with GI off and the rest of the lighting as it is with GI (`--gi off --ao on
  --reflections on --volumetric-fog on`).

The renderer measures each frame against the previous one reprojected through TAA's motion
vectors (`--stability-report`), so the camera's own motion cancels and what is left is the
picture changing by itself: GI noise, shimmer, popping. What is left with GI off (TAA's
resampling, disocclusion) is the baseline; R3 asks for GI on at most 1.25x of it.

A path starts from a pose and runs through segments, each with velocities in the camera's
frame (metres a second forward, right and up; degrees a second of yaw and pitch). The camera
holds the start pose until `settle` ticks after the hold (`hold_at`, `--hold-at`: the map's
animation held), so GI converges, then moves; the metric is averaged over the moving ticks, and
over the last second still before them.

Not part of `fe ci`: it needs a GPU with ray tracing. Results go to `test-results/gi-stability/`
(each run's report and `results.json`).
"""

from __future__ import annotations

import json
import math
import tomllib
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, cast

from fetools import runner
from fetools.errors import FeError

SPEC_FILE = Path("Tests") / "stability" / "stability.toml"
SIZE = (1280, 720)
TICK_RATE = 60
# Ticks after the motion so the last moving frames' measurements come back (they arrive a few
# frames late).
TAIL = 30
# Still ticks before the motion that the still figure averages.
STILL = 60
GI_OFF = ["--gi", "off", "--ao", "on", "--reflections", "on", "--volumetric-fog", "on"]


@dataclass(frozen=True)
class Segment:
    seconds: float
    forward: float = 0.0
    right: float = 0.0
    up: float = 0.0
    yaw: float = 0.0
    pitch: float = 0.0


@dataclass(frozen=True)
class CameraPath:
    name: str
    position: tuple[float, float, float]
    yaw: float
    pitch: float
    segments: tuple[Segment, ...]
    # GI on's moving mean at most this times GI off's (R3); None: reported only.
    ratio_limit: float | None = None


@dataclass(frozen=True)
class Demo:
    name: str
    map: str
    settle: int
    hold_at: int | None = None
    paths: tuple[CameraPath, ...] = field(default_factory=tuple)


def _segment(raw: dict[str, Any]) -> Segment:
    known = {"seconds", "forward", "right", "up", "yaw", "pitch"}
    unknown = set(raw) - known
    if unknown:
        raise KeyError(", ".join(sorted(unknown)))
    return Segment(**{k: float(v) for k, v in raw.items()})


def load_specs(project_dir: Path) -> list[Demo]:
    """The project's demos (`Tests/stability/stability.toml`)."""
    path = project_dir / SPEC_FILE
    if not path.is_file():
        return []
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    demos: list[Demo] = []
    for raw in cast("list[dict[str, Any]]", data.get("demo", [])):
        try:
            paths = tuple(
                CameraPath(
                    name=str(p["name"]),
                    position=cast(
                        "tuple[float, float, float]", tuple(float(x) for x in p["position"])
                    ),
                    yaw=float(p.get("yaw", 0.0)),
                    pitch=float(p.get("pitch", 0.0)),
                    segments=tuple(_segment(s) for s in p["segments"]),
                    ratio_limit=float(p["ratio_limit"]) if "ratio_limit" in p else None,
                )
                for p in cast("list[dict[str, Any]]", raw.get("path", []))
            )
            demos.append(
                Demo(
                    name=str(raw["name"]),
                    map=str(raw["map"]),
                    hold_at=int(raw["hold_at"]) if "hold_at" in raw else None,
                    settle=int(raw.get("settle", 240)),
                    paths=paths,
                )
            )
        except KeyError as e:
            raise FeError(f"{path}: a demo or path is missing or has an unknown key {e}") from e
        except (TypeError, ValueError) as e:
            raise FeError(f"{path}: {e}") from e
    return demos


def motion_ticks(path: CameraPath) -> int:
    return sum(round(s.seconds * TICK_RATE) for s in path.segments)


def camera_keys(path: CameraPath, start: int) -> list[dict[str, Any]]:
    """`--camera-path` keys: the start pose at `start`, then one key a tick through the
    segments (velocities in the camera's frame at each tick, so a turn while moving curves)."""
    x, y, z = path.position
    yaw, pitch = path.yaw, path.pitch
    tick = start
    keys = [{"tick": tick, "position": [x, y, z], "yaw": yaw, "pitch": pitch}]
    dt = 1.0 / TICK_RATE
    for s in path.segments:
        for _ in range(round(s.seconds * TICK_RATE)):
            a = math.radians(yaw)
            forward = (math.sin(a), 0.0, -math.cos(a))
            right = (math.cos(a), 0.0, math.sin(a))
            x += (forward[0] * s.forward + right[0] * s.right) * dt
            y += s.up * dt
            z += (forward[2] * s.forward + right[2] * s.right) * dt
            yaw += s.yaw * dt
            pitch = max(-89.0, min(89.0, pitch + s.pitch * dt))
            tick += 1
            keys.append({"tick": tick, "position": [x, y, z], "yaw": yaw, "pitch": pitch})
    return keys


def game_args(demo: Demo, frames: int, path_file: Path, report: Path, *, gi: bool) -> list[str]:
    args = [
        "--map",
        demo.map,
        "--frames",
        str(frames),
        "--headless",
        "--width",
        str(SIZE[0]),
        "--height",
        str(SIZE[1]),
        "--gpu",
        "auto",
        "--gpu-debug",
        "off",
        "--camera-path",
        str(path_file),
        "--stability-report",
        str(report),
    ]
    if demo.hold_at is not None:
        args += ["--hold-at", str(demo.hold_at)]
    return args if gi else args + GI_OFF


@dataclass(frozen=True)
class Window:
    """The metric over some ticks: mean, 95th percentile and worst frame (0..255 scale)."""

    mean: float
    p95: float
    worst: float
    frames: int


def window(frames: list[dict[str, Any]], first: int, last: int) -> Window:
    """Frames whose tick is in `first..=last`."""
    values = sorted(float(f["change"]) for f in frames if first <= int(f["tick"]) <= last)
    if not values:
        return Window(math.nan, math.nan, math.nan, 0)
    p95 = values[min(len(values) - 1, math.ceil(0.95 * len(values)) - 1)]
    return Window(sum(values) / len(values), p95, values[-1], len(values))


def measure(
    exe: Path, cwd: Path, demo: Demo, path: CameraPath, out: Path, *, gi: bool
) -> tuple[Window, Window]:
    """Runs one path; (moving, still) windows."""
    start = (demo.hold_at or 0) + demo.settle
    moving = motion_ticks(path)
    frames = start + moving + TAIL
    out.mkdir(parents=True, exist_ok=True)
    path_file = out / "camera_path.json"
    # Before the first key the camera holds it: the whole run up to the motion is still.
    keys = camera_keys(path, start)
    path_file.write_text(json.dumps({"keys": keys}) + "\n", encoding="utf-8", newline="\n")
    report = out / "stability.json"
    report.unlink(missing_ok=True)
    args = game_args(demo, frames, path_file, report, gi=gi)
    result = runner.run_game(exe, args, cwd=cwd, timeout=3600)
    found = runner.clean_exit_problems(result, ticks=frames, expect_logs=True)
    found += runner.gpu_problems(result.output)
    if found or not report.is_file():
        raise FeError(
            f"{' '.join(args)}: {'; '.join(found) or 'no stability report'}\n{result.output}"
        )
    data = json.loads(report.read_text(encoding="utf-8"))
    measured = cast("list[dict[str, Any]]", data["frames"])
    return window(measured, start + 1, start + moving), window(measured, start - STILL + 1, start)


def ratio(on: float, off: float) -> float:
    return on / off if off > 0 else math.inf


def run(exe: Path, cwd: Path, project_dir: Path, out: Path, only: str | None) -> bool:
    """Runs the demos' paths (or only demo or `demo/path` `only`) with GI on and off, prints each
    and writes `results.json` to `out`. Returns whether every path is within its limit."""
    demos = load_specs(project_dir)
    if not demos:
        raise FeError(f"no demos in {project_dir / SPEC_FILE}")
    results: list[dict[str, Any]] = []
    passed = True
    ran = 0
    for demo in demos:
        for path in demo.paths:
            if only is not None and only not in (demo.name, f"{demo.name}/{path.name}"):
                continue
            ran += 1
            base = out / demo.name / path.name
            on_moving, on_still = measure(exe, cwd, demo, path, base / "gi", gi=True)
            off_moving, off_still = measure(exe, cwd, demo, path, base / "gi-off", gi=False)
            r = ratio(on_moving.mean, off_moving.mean)
            over = path.ratio_limit is not None and not r <= path.ratio_limit
            passed = passed and not over
            print(
                f"{demo.name}/{path.name}: moving {on_moving.mean:.3f}"
                f" (GI off {off_moving.mean:.3f}, {r:.2f}x)"
                f", 95th percentile {on_moving.p95:.3f} ({off_moving.p95:.3f})"
                f", worst {on_moving.worst:.3f} ({off_moving.worst:.3f})"
                f"; still {on_still.mean:.3f} ({off_still.mean:.3f})"
                + (f" -- over {path.ratio_limit}x" if over else "")
            )
            results.append(
                {
                    "demo": demo.name,
                    "path": path.name,
                    "map": demo.map,
                    "ratio": r,
                    "ratio_limit": path.ratio_limit,
                    "gi": {"moving": on_moving.__dict__, "still": on_still.__dict__},
                    "gi_off": {"moving": off_moving.__dict__, "still": off_still.__dict__},
                    "over_limit": over,
                }
            )
    if ran == 0:
        raise FeError(f"no demo or path {only!r} in {project_dir / SPEC_FILE}")
    out.mkdir(parents=True, exist_ok=True)
    (out / "results.json").write_text(
        json.dumps(results, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    return passed
