"""`fe perf`: reproducible performance runs and comparisons (TESTING.md → Performance gate).

`fe perf run` packages a development build, runs it several times per map from an isolated
copy with fixed settings and `--perf-report`, and writes the median of the runs to
`perf/results/<date>-<commit>-<gpu>.json`:
- the startup map (Boot): metrics without a prefix, as since M2.4;
- the M2.7 gate scenes `Maps/Instances1k|10k|100k` (`Instances1M` with `--stretch`): metrics
  prefixed with the map name, e.g. `Instances100k.cpu_frame_ms.median`;
- the M3 exit demo `Maps/ImportedScene` (recorded, not gated), with the time its scenes took
  to load and place (`ImportedScene.scenes_load_ms`);
- the M4 exit demo `Maps/VGeoField` at its own settings ([`MAP_RUNS`]: 2560x1440 in a hidden
  window, a 6 MiB page pool), with the virtual geometry culling + raster time
  (`VGeoField.vgeo_cull_raster_ms`, the sum of those passes' medians) and streaming catch-up
  after its camera cuts (`VGeoField.streaming.catchup_frames.max`), checked against the
  virtual-geometry.md targets (reported, not gated: they are set for an RTX 3070-class GPU);
- the M5 exit demo `Maps/VTGallery` at 2560x1440 with a 32 MiB virtual texture cache per
  format: the feedback and update passes' cost (`VTGallery.vt_feedback_update_ms`, the `vt-*`
  passes' medians summed) against the virtual-texturing.md target of 0.3 ms, and the streaming
  catch-up after its camera cuts (`VTGallery.vt_streaming.catchup_frames.max`; reported);
- the M6 exit demo `Maps/LightingLab` at 2560x1440 for 960 frames (its four labelled shots):
  the sun's shadow passes per frame in the still shot (`LightingLab.lab_static_vsm_ms`, target
  0.5 ms) and while the camera spins (`LightingLab.lab_rotation_vsm_ms`, 2.5 ms), and the
  clustered lighting of the 1,000-light dusk shot (`LightingLab.lab_dusk_lights_ms`: light
  culling plus material shading, 1.5 ms), against the lighting-and-shadows.md targets
  (reported, not gated: they are set for an RTX 3070-class GPU);
- the M7 exit demos ([`GI_MAPS`]) at 2560x1440, each four times ([`GI_VARIANTS`], keys such as
  `Maps/GICornell#low`, metrics prefixed `GICornell.low.`): v1's probes at the Low and the
  Medium quality tier (`--gi-screen-probes off`), the default GI (GI v2's screen probes on the
  world radiance cache, at Medium's reflections and GTAO) and with GI off. A variant's cost
  (`GICornell.gi_low_ms`, `gi_medium_ms`, `gi_screen_ms`) is how much longer its GPU frame is
  (`gpu_pass_ms.frame`: the first pass's start to the last one's end) than the GI-off run's: the
  GI passes, GI's share of material shading and any overlap, counted once. `gi_passes_ms` sums
  the GI passes alone (the probes or the cache and screen probes, GTAO, RT reflections). Against
  the targets of 1.5 and 3 ms for v1's tiers and GI v2's R6 High budget of 5 ms for the screen
  probes (reported, not gated: they are set for an RTX 3070-class GPU).

Runs are interleaved (every map once, then again), so slow drift of the machine's state affects
all maps alike. They are unpaced (`--pace off`, one tick per frame as fast as the machine
allows) with the main thread polling instead of blocking (`--wait spin`): paced to the tick, the
GPU and the CPU idled most of each frame and set their clocks from the load, so timings followed
it. The streaming demos stay paced (`MapRun.paced`): their catch-up is counted in frames. So do
the gate maps, on the performance cores ([`GATE_EXTRA`]): the gate compares CPU work, which
grew with GPU load when the 100k map was GPU-bound. Results
record the pacing (`settings.paced`) and are only compared with alike ones. The **gate**
(TESTING.md): median CPU frame time at 100k instances <= 1.10x the median at 1k, and <= 2.0 ms.
`fe perf compare A B` flags regressions >5% and fails above 10%, only between results of the
same GPU, driver, rendered size and pacing.
"""

import json
import os
import platform
import re
import statistics
import tempfile
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, cast

from fetools import proc, runner
from fetools.errors import FeError

FORMAT = "fe.perf.result"
VERSION = 2
FLAG_PERCENT = 5.0
FAIL_PERCENT = 10.0
DEFAULT_RUNS = 3
DEFAULT_FRAMES = 720
GATE_MAPS = ("Maps/Instances1k", "Maps/Instances10k", "Maps/Instances100k")
# Recorded and compared, not gated.
DATA_MAPS = ("Maps/ImportedScene", "Maps/VGeoField", "Maps/VTGallery", "Maps/LightingLab")
STRETCH_MAP = "Maps/Instances1M"
# The gate maps run paced, so neither the 1k nor the 100k map is GPU-bound (unpaced, the 100k
# one was, and the driver's work on the CPU took longer while the GPU was busy: x1.25), and on
# the performance cores (on a hybrid CPU a run otherwise landed on a performance or an
# efficiency core, two modes about 1.4x apart). `--wait spin` keeps the core from idling.
GATE_EXTRA = ("--cpu-cores", "performance")
GATE_RATIO = 1.10
GATE_ABSOLUTE_MS = 2.0
# Virtual geometry targets (virtual-geometry.md, v1, RTX 3070-class GPU at 1440p).
VGEO_MAP = "Maps/VGeoField"
VGEO_CULL_RASTER_MS = 3.0
VGEO_CATCHUP_FRAMES = 4
# Virtual texturing target (virtual-texturing.md, v1): feedback + update GPU time per frame.
VT_MAP = "Maps/VTGallery"
VT_FEEDBACK_UPDATE_MS = 0.3
# Lighting targets (lighting-and-shadows.md, v1): from the demo's labelled shots.
LAB_MAP = "Maps/LightingLab"
LAB_STATIC_VSM_MS = 0.5
LAB_ROTATION_VSM_MS = 2.5
LAB_DUSK_LIGHTS_MS = 1.5
# GI targets (global-illumination.md's v1 tiers; gi-v2-design.md R6's High for the screen
# probes): GI passes plus GI's shading share.
GI_MAPS = ("Maps/GICornell", "Maps/GIInterior", "Maps/GIOutdoor")
# Frames of a GI demo's runs when not the run's: GIInterior's whole cycle (door, lamp) and
# GIOutdoor's whole day.
GI_FRAMES = {"Maps/GIInterior": 1440, "Maps/GIOutdoor": 2880}
GI_VARIANTS = {
    "low": ("--gi-screen-probes", "off", "--gi-quality", "low"),
    "medium": ("--gi-screen-probes", "off", "--gi-quality", "medium"),
    "screen": ("--gi-screen-probes", "on", "--gi-quality", "medium"),
    "off": ("--gi", "off"),
}
GI_TIER_MS = {"low": 1.5, "medium": 3.0, "screen": 5.0}
# GPU passes of GI (v1's probes, the cache and the screen probes), GTAO and RT reflections: name
# prefixes.
GI_PASSES = ("gi-", "gtao", "rt-reflect", "reflect-")
# GPU passes that make up visibility culling and raster (both occlusion passes, the HZB and
# the page requests; not material shading or the resolve): name prefixes.
VGEO_CULL_RASTER_PASSES = (
    "cull-",
    "vinstance-args",
    "select-clusters",
    "cluster-args",
    "occlusion-args",
    "retest-clusters",
    "vis-clear",
    "vis-raster",
    "hzb-",
    "vgeo-requests",
)


@dataclass(frozen=True)
class MapRun:
    """Settings of one map that differ from the run's."""

    width: int
    height: int
    window: str = "windowed"
    extra: tuple[str, ...] = ()
    # Frames instead of the run's (a scripted camera's full cycle).
    frames: int | None = None
    # Paced to the tick, as played: streaming catch-up is counted in frames, and unpaced frames
    # are a few milliseconds long, so the same I/O spans more of them.
    paced: bool = False


# The M4 demo runs at the target's 1440p (hidden: the size must not depend on the monitor) with
# a page pool smaller than its streamed pages (79), so camera cuts evict and stream.
MAP_RUNS: dict[str, MapRun] = {
    VGEO_MAP: MapRun(2560, 1440, window="hidden", extra=("--page-pool", "6"), paced=True),
    # The M5 demo: a cache of about a tenth of its tile data, so cuts evict and stream.
    VT_MAP: MapRun(2560, 1440, window="hidden", extra=("--vt-cache", "32"), paced=True),
    # The M6 demo: its four 240-tick shots (still, pan, spin, dusk).
    LAB_MAP: MapRun(2560, 1440, window="hidden", frames=960),
    # The M7 demos: each at both tiers and without GI.
    **{
        f"{m}#{variant}": MapRun(2560, 1440, window="hidden", extra=extra, frames=GI_FRAMES.get(m))
        for m in GI_MAPS
        for variant, extra in GI_VARIANTS.items()
    },
}
# Every GI demo run (`fe perf run` runs them with the data maps).
GI_RUNS = tuple(f"{m}#{variant}" for m in GI_MAPS for variant in GI_VARIANTS)


def map_path(key: str) -> str:
    """The map of a run key: `Maps/GICornell` for `Maps/GICornell#low`."""
    return key.split("#", 1)[0]


@dataclass(frozen=True)
class RunSettings:
    runs: int = DEFAULT_RUNS
    frames: int = DEFAULT_FRAMES
    width: int = 1920
    height: int = 1080
    # `None` = the project's startup map.
    maps: tuple[str | None, ...] = (None, *GATE_MAPS, *DATA_MAPS)

    def map_run(self, map_name: str | None) -> MapRun:
        if map_name in (*GATE_MAPS, STRETCH_MAP):
            return MapRun(self.width, self.height, extra=GATE_EXTRA, paced=True)
        default = MapRun(self.width, self.height)
        return MAP_RUNS.get(map_name, default) if map_name else default

    def game_args(self, report: Path, map_name: str | None = None) -> list[str]:
        run = self.map_run(map_name)
        return [
            *(["--map", map_path(map_name)] if map_name else []),
            "--frames",
            str(run.frames or self.frames),
            # Windowed with a fixed client size: borderless follows the monitor's resolution,
            # which would make results depend on the display.
            "--window",
            run.window,
            "--width",
            str(run.width),
            "--height",
            str(run.height),
            *run.extra,
            "--vsync",
            "off",
            # Unpaced: a GPU that idles between real-time frames picks its clocks from the
            # load, so pass timings would follow how busy each frame happens to keep it.
            "--pace",
            "on" if run.paced else "off",
            # The main thread polls for the next tick and a free frame slot: a thread that
            # idles for most of a frame runs its own work more slowly (a lower clock, or an
            # efficiency core), and it showed in the CPU frame time.
            "--wait",
            "spin",
            "--gpu",
            "auto",
            "--gpu-debug",
            "off",
            "--perf-report",
            str(report),
        ]


def results_dir(root: Path) -> Path:
    return root / "perf" / "results"


def _dict(value: Any) -> dict[str, Any]:
    return cast("dict[str, Any]", value) if isinstance(value, dict) else {}


def metrics(report: dict[str, Any]) -> dict[str, float]:
    """Flat `name -> milliseconds` of one run report (or of an aggregated result)."""
    out: dict[str, float] = {}
    for section in ("cpu_frame_ms", "frame_interval_ms"):
        stats = _dict(report.get(section))
        for stat in ("median", "p95"):
            if isinstance(stats.get(stat), (int, float)):
                out[f"{section}.{stat}"] = float(stats[stat])
    load = _dict(report.get("context")).get("scenes_load_ms")
    if isinstance(load, (int, float)):
        out["scenes_load_ms"] = float(load)
    cull_raster: list[float] = []
    gi_passes = 0.0
    for name, stats_any in _dict(report.get("gpu_pass_ms")).items():
        stats = _dict(stats_any)
        for stat in ("median", "p95"):
            if isinstance(stats.get(stat), (int, float)):
                out[f"gpu_pass_ms.{name}.{stat}"] = float(stats[stat])
        median = stats.get("median")
        if name.startswith(VGEO_CULL_RASTER_PASSES) and isinstance(median, (int, float)):
            cull_raster.append(float(median))
        if name.startswith(GI_PASSES) and isinstance(median, (int, float)):
            gi_passes += float(median)
    out["gi_passes_ms"] = gi_passes
    vt = _dict(report.get("vt_streaming"))
    if vt:
        vt_passes: list[float] = []
        for name, stats in _dict(report.get("gpu_pass_ms")).items():
            median = _dict(stats).get("median")
            if name.startswith("vt-") and isinstance(median, (int, float)):
                vt_passes.append(float(median))
        out["vt_feedback_update_ms"] = sum(vt_passes)
        frames = _dict(vt.get("catchup_frames"))
        if isinstance(frames.get("max"), (int, float)):
            out["vt_streaming.catchup_frames.max"] = float(frames["max"])
    by_label = _dict(report.get("gpu_pass_ms_by_label"))
    for name, label, prefixes in (
        ("lab_static_vsm_ms", "static", ("vsm-",)),
        ("lab_rotation_vsm_ms", "rotation", ("vsm-",)),
        ("lab_dusk_lights_ms", "dusk", ("light-cull", "vis-shade")),
    ):
        cost = per_frame_ms(_dict(by_label.get(label)), prefixes)
        if cost is not None:
            out[name] = cost
    streaming = _dict(report.get("streaming"))
    if streaming:
        if cull_raster:
            out["vgeo_cull_raster_ms"] = sum(cull_raster)
        for section in ("catchup_frames", "catchup_ms"):
            stats = _dict(streaming.get(section))
            if isinstance(stats.get("max"), (int, float)):
                out[f"streaming.{section}.max"] = float(stats["max"])
            elif streaming.get("catchups") == 0:
                out[f"streaming.{section}.max"] = 0.0
    return out


def per_frame_ms(passes: dict[str, Any], prefixes: tuple[str, ...]) -> float | None:
    """The average GPU time per frame of the passes named with `prefixes` in one label's pass
    statistics: each pass's mean weighted by how many of the label's frames ran it (some, such
    as shadow invalidation, run only when something moved)."""
    samples = [_dict(s).get("samples") for s in passes.values()]
    frames = max((s for s in samples if isinstance(s, (int, float))), default=0)
    if not frames:
        return None
    total = 0.0
    for name, stats_any in passes.items():
        stats = _dict(stats_any)
        mean, count = stats.get("mean"), stats.get("samples")
        if (
            name.startswith(prefixes)
            and isinstance(mean, (int, float))
            and isinstance(count, (int, float))
        ):
            total += float(mean) * float(count) / float(frames)
    return total


def lab_targets(metrics_by_name: dict[str, float]) -> dict[str, Any] | None:
    """The lighting targets from aggregated metrics (`None` without the demo map)."""
    prefix = map_prefix(LAB_MAP)
    values = {
        key: metrics_by_name.get(prefix + key)
        for key in ("lab_static_vsm_ms", "lab_rotation_vsm_ms", "lab_dusk_lights_ms")
    }
    static, rotation, dusk = values.values()
    if static is None or rotation is None or dusk is None:
        return None
    return {
        "static_vsm_ms": static,
        "max_static_vsm_ms": LAB_STATIC_VSM_MS,
        "rotation_vsm_ms": rotation,
        "max_rotation_vsm_ms": LAB_ROTATION_VSM_MS,
        "dusk_lights_ms": dusk,
        "max_dusk_lights_ms": LAB_DUSK_LIGHTS_MS,
        "pass": static <= LAB_STATIC_VSM_MS
        and rotation <= LAB_ROTATION_VSM_MS
        and dusk <= LAB_DUSK_LIGHTS_MS,
    }


def gi_costs(metrics_by_name: dict[str, float]) -> dict[str, float]:
    """Each GI demo's cost per tier (`GICornell.gi_low_ms`, ...): how much longer the tier's GPU
    frame is than the GI-off run's."""
    out: dict[str, float] = {}
    for m in GI_MAPS:
        name = m.rsplit("/", 1)[-1]
        frame = "gpu_pass_ms.frame.median"
        off = metrics_by_name.get(f"{name}.off.{frame}")
        for tier in GI_TIER_MS:
            on = metrics_by_name.get(f"{name}.{tier}.{frame}")
            if off is not None and on is not None:
                out[f"{name}.gi_{tier}_ms"] = max(on - off, 0.0)
    return out


def gi_targets(metrics_by_name: dict[str, float]) -> dict[str, Any] | None:
    """The GI tier targets from aggregated metrics (`None` without the demos)."""
    costs = gi_costs(metrics_by_name)
    if not costs:
        return None
    demos: dict[str, Any] = {}
    for key, cost in costs.items():
        name, tier = key.split(".", 1)
        tier = tier.removeprefix("gi_").removesuffix("_ms")
        demos.setdefault(name, {})[f"{tier}_ms"] = cost
    return {
        "demos": demos,
        "max_low_ms": GI_TIER_MS["low"],
        "max_medium_ms": GI_TIER_MS["medium"],
        "max_screen_ms": GI_TIER_MS["screen"],
        "pass": all(
            cost <= GI_TIER_MS[key.split(".", 1)[1].removeprefix("gi_").removesuffix("_ms")]
            for key, cost in costs.items()
        ),
    }


def vt_targets(metrics_by_name: dict[str, float]) -> dict[str, Any] | None:
    """The virtual texturing target from aggregated metrics (`None` without the demo map)."""
    cost = metrics_by_name.get(map_prefix(VT_MAP) + "vt_feedback_update_ms")
    if cost is None:
        return None
    return {
        "feedback_update_ms": cost,
        "max_feedback_update_ms": VT_FEEDBACK_UPDATE_MS,
        "catchup_frames": metrics_by_name.get(
            map_prefix(VT_MAP) + "vt_streaming.catchup_frames.max"
        ),
        "pass": cost <= VT_FEEDBACK_UPDATE_MS,
    }


def vgeo_targets(metrics_by_name: dict[str, float]) -> dict[str, Any] | None:
    """The virtual geometry targets from aggregated metrics (`None` without the demo map)."""
    prefix = map_prefix(VGEO_MAP)
    cull_raster = metrics_by_name.get(prefix + "vgeo_cull_raster_ms")
    catchup = metrics_by_name.get(prefix + "streaming.catchup_frames.max")
    if cull_raster is None or catchup is None:
        return None
    return {
        "cull_raster_ms": cull_raster,
        "max_cull_raster_ms": VGEO_CULL_RASTER_MS,
        "catchup_frames": catchup,
        "max_catchup_frames": VGEO_CATCHUP_FRAMES,
        "pass": cull_raster <= VGEO_CULL_RASTER_MS and catchup <= VGEO_CATCHUP_FRAMES,
    }


def aggregate(reports: list[dict[str, Any]]) -> dict[str, float]:
    """Median across runs of every metric present in all runs."""
    per_run = [metrics(r) for r in reports]
    common: set[str] = set(per_run[0]).intersection(*per_run[1:]) if per_run else set()
    return {name: statistics.median(m[name] for m in per_run) for name in sorted(common)}


def machine_key(result: dict[str, Any]) -> str:
    """What must match for two results to be comparable: GPU, driver, rendered size and frame
    pacing (results from before `--pace off` have no `paced` and were paced)."""
    gpu = _dict(_dict(result.get("machine")).get("gpu"))
    settings = _dict(result.get("settings"))
    paced = "paced" if settings.get("paced", True) else "unpaced"
    return f"{gpu.get('name')}|{gpu.get('driver')}|{settings.get('actual_size')}|{paced}"


def slug(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-") or "unknown"


def _commit(root: Path) -> str:
    result = proc.capture(["git", "rev-parse", "--short", "HEAD"], cwd=root)
    commit = result.stdout.strip() or "unknown"
    dirty = proc.capture(["git", "status", "--porcelain"], cwd=root).stdout.strip()
    return f"{commit}-dirty" if dirty else commit


def map_prefix(map_name: str | None) -> str:
    """Metric prefix of a map: '' for the startup map, `Instances100k.` for `Maps/Instances100k`,
    `GICornell.low.` for the run `Maps/GICornell#low`."""
    return "" if map_name is None else map_name.rsplit("/", 1)[-1].replace("#", ".") + "."


def gate(metrics_by_name: dict[str, float]) -> dict[str, Any] | None:
    """The M2.7 flat-CPU gate from aggregated metrics (`None` without the gate maps)."""
    low = metrics_by_name.get("Instances1k.cpu_frame_ms.median")
    high = metrics_by_name.get("Instances100k.cpu_frame_ms.median")
    if low is None or high is None or low <= 0:
        return None
    ratio = high / low
    return {
        "cpu_1k_ms": low,
        "cpu_100k_ms": high,
        "ratio": ratio,
        "max_ratio": GATE_RATIO,
        "max_ms": GATE_ABSOLUTE_MS,
        "pass": ratio <= GATE_RATIO and high <= GATE_ABSOLUTE_MS,
    }


def build_result(
    reports: dict[str | None, list[dict[str, Any]]], settings: RunSettings, commit: str
) -> dict[str, Any]:
    first = next(iter(reports.values()))[0]
    merged: dict[str, float] = {}
    runs: dict[str, list[dict[str, float]]] = {}
    for map_name, map_reports in reports.items():
        prefix = map_prefix(map_name)
        merged.update({prefix + k: v for k, v in aggregate(map_reports).items()})
        runs[map_name or "startup"] = [metrics(r) for r in map_reports]
    merged.update(gi_costs(merged))
    instances = {
        (map_name or "startup"): _dict(r[0].get("context")).get("instances")
        for map_name, r in reports.items()
    }
    gpu = _dict(_dict(first.get("gpu")).get("adapter"))
    return {
        "format": FORMAT,
        "version": VERSION,
        "date": datetime.now(UTC).isoformat(timespec="seconds"),
        "commit": commit,
        "machine": {
            "gpu": {"name": gpu.get("name"), "driver": gpu.get("driver_version")},
            "cpu": platform.processor(),
            "os": platform.platform(),
            "logical_cpus": os.cpu_count(),
        },
        "settings": {
            "runs": settings.runs,
            "paced": False,
            "wait": "spin",
            "gate_runs": {"paced": True, "extra": list(GATE_EXTRA)},
            "frames": settings.frames,
            "requested_size": [settings.width, settings.height],
            "actual_size": [
                _dict(first.get("context")).get("width"),
                _dict(first.get("context")).get("height"),
            ],
            "warmup_frames": first.get("warmup_frames"),
            "maps": [m or "startup" for m in reports],
            "map_runs": {
                m: {
                    "size": [r.width, r.height],
                    "window": r.window,
                    "extra": list(r.extra),
                    "frames": r.frames,
                    "paced": r.paced,
                }
                for m, r in MAP_RUNS.items()
                if m in reports
            },
            "instances": instances,
        },
        "metrics": merged,
        "gate": gate(merged),
        "vgeo_targets": vgeo_targets(merged),
        "vt_targets": vt_targets(merged),
        "lab_targets": lab_targets(merged),
        "gi_targets": gi_targets(merged),
        "runs": runs,
    }


def run(root: Path, exe: Path, staged: Path, settings: RunSettings) -> tuple[Path, bool]:
    """Runs every map `settings.runs` times (interleaved) and writes the aggregated result.
    Returns the result path and whether the gate passed (or did not apply)."""
    reports: dict[str | None, list[dict[str, Any]]] = {m: [] for m in settings.maps}
    with tempfile.TemporaryDirectory(prefix="fe-perf-") as scratch:
        copy = runner.isolated_copy(staged, Path(scratch))
        copy_exe = copy / exe.name
        for index in range(settings.runs):
            for map_index, map_name in enumerate(settings.maps):
                report_path = Path(scratch) / f"run{index}-{map_index}.json"
                result = runner.run_game(
                    copy_exe, settings.game_args(report_path, map_name), cwd=copy, timeout=900
                )
                if result.returncode != 0 or not report_path.is_file():
                    raise FeError(
                        f"perf run {index} of {map_name or 'the startup map'} failed "
                        f"(exit {result.returncode}):\n{result.output}"
                    )
                reports[map_name].append(
                    cast("dict[str, Any]", json.loads(report_path.read_text("utf-8")))
                )
    result = build_result(reports, settings, _commit(root))
    gpu_name = str(_dict(_dict(result["machine"]).get("gpu")).get("name"))
    stamp = datetime.now(UTC).strftime("%Y%m%d-%H%M")
    out = results_dir(root) / f"{stamp}-{result['commit']}-{slug(gpu_name)}.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8", newline="\n")
    for name, value in result["metrics"].items():
        print(f"  {name:52} {value:9.4f} ms")
    print(f"fe perf: wrote {out}")
    targets = cast("dict[str, Any] | None", result["vgeo_targets"])
    if targets is not None:
        print(
            f"fe perf: virtual geometry targets {'met' if targets['pass'] else 'MISSED'} "
            f"(not gated): culling + raster {targets['cull_raster_ms']:.3f} ms "
            f"(<= {VGEO_CULL_RASTER_MS:.1f}), streaming catch-up {targets['catchup_frames']:.0f} "
            f"frames (<= {VGEO_CATCHUP_FRAMES}) on this GPU at 2560x1440"
        )
    lab = cast("dict[str, Any] | None", result["lab_targets"])
    if lab is not None:
        print(
            f"fe perf: lighting targets {'met' if lab['pass'] else 'MISSED'} (not gated): "
            f"sun shadows {lab['static_vsm_ms']:.3f} ms still (<= {LAB_STATIC_VSM_MS}), "
            f"{lab['rotation_vsm_ms']:.3f} ms spinning (<= {LAB_ROTATION_VSM_MS}); "
            f"1,000 lights {lab['dusk_lights_ms']:.3f} ms (<= {LAB_DUSK_LIGHTS_MS})"
        )
    vt = cast("dict[str, Any] | None", result["vt_targets"])
    if vt is not None:
        print(
            f"fe perf: virtual texturing target {'met' if vt['pass'] else 'MISSED'} (not gated): "
            f"feedback + update {vt['feedback_update_ms']:.4f} ms (<= {VT_FEEDBACK_UPDATE_MS}), "
            f"streaming catch-up after cuts {vt['catchup_frames']} frames"
        )
    gi = cast("dict[str, Any] | None", result["gi_targets"])
    if gi is not None:
        nan = float("nan")
        costs = ", ".join(
            f"{name} {d.get('low_ms', nan):.3f} / {d.get('medium_ms', nan):.3f}"
            f" / {d.get('screen_ms', nan):.3f}"
            for name, d in cast("dict[str, dict[str, float]]", gi["demos"]).items()
        )
        print(
            f"fe perf: GI tier targets {'met' if gi['pass'] else 'MISSED'} (not gated): "
            f"v1 Low / v1 Medium / screen probes ms {costs} "
            f"(<= {GI_TIER_MS['low']} / {GI_TIER_MS['medium']} / {GI_TIER_MS['screen']})"
        )
    verdict = cast("dict[str, Any] | None", result["gate"])
    if verdict is None:
        return out, True
    print(
        f"fe perf: gate {'PASS' if verdict['pass'] else 'FAIL'}: CPU frame median "
        f"{verdict['cpu_100k_ms']:.4f} ms at 100k vs {verdict['cpu_1k_ms']:.4f} ms at 1k "
        f"(x{verdict['ratio']:.3f}; limits x{GATE_RATIO:.2f} and {GATE_ABSOLUTE_MS:.1f} ms)"
    )
    return out, bool(verdict["pass"])


@dataclass(frozen=True)
class Comparison:
    lines: list[str]
    regressions: list[str]
    flagged: list[str]
    comparable: bool


def compare(baseline: dict[str, Any], current: dict[str, Any]) -> Comparison:
    """Per-metric change from `baseline` to `current` (higher = slower)."""
    if machine_key(baseline) != machine_key(current):
        return Comparison(
            [f"not comparable: {machine_key(baseline)} vs {machine_key(current)}"], [], [], False
        )
    base = cast("dict[str, float]", baseline.get("metrics", {}))
    now = cast("dict[str, float]", current.get("metrics", {}))
    lines: list[str] = []
    regressions: list[str] = []
    flagged: list[str] = []
    for name in sorted(set(base) & set(now)):
        before, after = base[name], now[name]
        change = 0.0 if before == 0 else (after - before) / before * 100.0
        mark = ""
        if change > FAIL_PERCENT:
            regressions.append(name)
            mark = "  REGRESSION"
        elif change > FLAG_PERCENT:
            flagged.append(name)
            mark = "  flag"
        lines.append(f"{name:52} {before:9.4f} -> {after:9.4f} ms ({change:+6.1f}%){mark}")
    return Comparison(lines, regressions, flagged, True)


def compare_files(a: Path, b: Path) -> int:
    baseline = cast("dict[str, Any]", json.loads(a.read_text("utf-8")))
    current = cast("dict[str, Any]", json.loads(b.read_text("utf-8")))
    result = compare(baseline, current)
    for line in result.lines:
        print(line)
    if not result.comparable:
        return 2
    if result.regressions:
        print(f"fe perf: {len(result.regressions)} regression(s) over {FAIL_PERCENT:.0f}%")
        return 1
    print("fe perf: no regressions over the fail threshold")
    return 0


def latest(root: Path) -> Path | None:
    files = sorted(results_dir(root).glob("*.json"))
    return files[-1] if files else None
