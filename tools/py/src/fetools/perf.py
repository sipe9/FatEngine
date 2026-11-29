"""`fe perf`: reproducible performance runs and comparisons (TESTING.md → Performance gate).

`fe perf run` packages a development build, runs it several times from an isolated copy with
fixed settings and `--perf-report`, and writes the median of the runs to
`perf/results/<date>-<commit>-<gpu>.json`. `fe perf compare A B` flags regressions >5% and
fails above 10%, only between results of the same GPU and driver.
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
VERSION = 1
FLAG_PERCENT = 5.0
FAIL_PERCENT = 10.0
DEFAULT_RUNS = 3
DEFAULT_FRAMES = 720


@dataclass(frozen=True)
class RunSettings:
    runs: int = DEFAULT_RUNS
    frames: int = DEFAULT_FRAMES
    width: int = 1920
    height: int = 1080

    def game_args(self, report: Path) -> list[str]:
        return [
            "--frames",
            str(self.frames),
            # Windowed with a fixed client size: borderless follows the monitor's resolution,
            # which would make results depend on the display.
            "--window",
            "windowed",
            "--width",
            str(self.width),
            "--height",
            str(self.height),
            "--vsync",
            "off",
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
    for name, stats_any in _dict(report.get("gpu_pass_ms")).items():
        stats = _dict(stats_any)
        for stat in ("median", "p95"):
            if isinstance(stats.get(stat), (int, float)):
                out[f"gpu_pass_ms.{name}.{stat}"] = float(stats[stat])
    return out


def aggregate(reports: list[dict[str, Any]]) -> dict[str, float]:
    """Median across runs of every metric present in all runs."""
    per_run = [metrics(r) for r in reports]
    common: set[str] = set(per_run[0]).intersection(*per_run[1:]) if per_run else set()
    return {name: statistics.median(m[name] for m in per_run) for name in sorted(common)}


def machine_key(result: dict[str, Any]) -> str:
    """What must match for two results to be comparable: GPU, driver and rendered size."""
    gpu = _dict(_dict(result.get("machine")).get("gpu"))
    size = _dict(result.get("settings")).get("actual_size")
    return f"{gpu.get('name')}|{gpu.get('driver')}|{size}"


def slug(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-") or "unknown"


def _commit(root: Path) -> str:
    result = proc.capture(["git", "rev-parse", "--short", "HEAD"], cwd=root)
    commit = result.stdout.strip() or "unknown"
    dirty = proc.capture(["git", "status", "--porcelain"], cwd=root).stdout.strip()
    return f"{commit}-dirty" if dirty else commit


def build_result(
    reports: list[dict[str, Any]], settings: RunSettings, commit: str
) -> dict[str, Any]:
    first = reports[0]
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
            "frames": settings.frames,
            "requested_size": [settings.width, settings.height],
            "actual_size": [
                _dict(first.get("context")).get("width"),
                _dict(first.get("context")).get("height"),
            ],
            "warmup_frames": first.get("warmup_frames"),
        },
        "metrics": aggregate(reports),
        "runs": [metrics(r) for r in reports],
    }


def run(root: Path, exe: Path, staged: Path, settings: RunSettings) -> Path:
    """Runs the staged build `settings.runs` times and writes the aggregated result."""
    reports: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="fe-perf-") as scratch:
        copy = runner.isolated_copy(staged, Path(scratch))
        copy_exe = copy / exe.name
        for index in range(settings.runs):
            report_path = Path(scratch) / f"run{index}.json"
            result = runner.run_game(
                copy_exe, settings.game_args(report_path), cwd=copy, timeout=900
            )
            if result.returncode != 0 or not report_path.is_file():
                raise FeError(
                    f"perf run {index} failed (exit {result.returncode}):\n{result.output}"
                )
            reports.append(cast("dict[str, Any]", json.loads(report_path.read_text("utf-8"))))
    result = build_result(reports, settings, _commit(root))
    gpu_name = str(_dict(_dict(result["machine"]).get("gpu")).get("name"))
    stamp = datetime.now(UTC).strftime("%Y%m%d-%H%M")
    out = results_dir(root) / f"{stamp}-{result['commit']}-{slug(gpu_name)}.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8", newline="\n")
    for name, value in result["metrics"].items():
        print(f"  {name:40} {value:9.4f} ms")
    print(f"fe perf: wrote {out}")
    return out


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
        lines.append(f"{name:40} {before:9.4f} -> {after:9.4f} ms ({change:+6.1f}%){mark}")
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
