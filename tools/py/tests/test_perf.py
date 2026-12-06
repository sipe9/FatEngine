from typing import Any

import pytest

from fetools import perf


def _report(cpu_median: float, upload_median: float) -> dict[str, Any]:
    return {
        "format": "fe.perf",
        "gpu": {"adapter": {"name": "GPU X", "driver_version": "1.2"}},
        "context": {"width": 1920, "height": 1080},
        "warmup_frames": 120,
        "cpu_frame_ms": {"median": cpu_median, "p95": cpu_median * 2, "samples": 600},
        "frame_interval_ms": {"median": 16.6, "p95": 17.0},
        "gpu_pass_ms": {"upload": {"median": upload_median, "p95": upload_median}},
    }


def test_metrics_flatten_reports() -> None:
    m = perf.metrics(_report(1.0, 0.2))
    assert m["cpu_frame_ms.median"] == 1.0
    assert m["cpu_frame_ms.p95"] == 2.0
    assert m["gpu_pass_ms.upload.median"] == 0.2
    assert "scenes_load_ms" not in m, "maps without placed scenes"
    loaded = _report(1.0, 0.2)
    loaded["context"]["scenes_load_ms"] = 48.5
    assert perf.metrics(loaded)["scenes_load_ms"] == 48.5
    assert "Maps/ImportedScene" in perf.RunSettings().maps
    assert "frame_interval_ms.median" in m


def test_aggregate_takes_the_median_of_runs() -> None:
    reports = [_report(1.0, 0.2), _report(3.0, 0.1), _report(2.0, 0.3)]
    agg = perf.aggregate(reports)
    assert agg["cpu_frame_ms.median"] == 2.0
    assert agg["gpu_pass_ms.upload.median"] == 0.2


def test_result_records_machine_settings_and_runs() -> None:
    result = perf.build_result({None: [_report(1.0, 0.2)]}, perf.RunSettings(runs=1), "abc123")
    assert result["machine"]["gpu"] == {"name": "GPU X", "driver": "1.2"}
    assert result["settings"]["actual_size"] == [1920, 1080]
    assert result["commit"] == "abc123"
    assert len(result["runs"]["startup"]) == 1
    assert result["gate"] is None


def test_compare_flags_and_fails_regressions() -> None:
    base = perf.build_result({None: [_report(1.00, 0.200)]}, perf.RunSettings(runs=1), "a")
    slower = perf.build_result({None: [_report(1.07, 0.230)]}, perf.RunSettings(runs=1), "b")
    result = perf.compare(base, slower)
    assert result.comparable
    assert "cpu_frame_ms.median" in result.flagged  # +7%
    assert "gpu_pass_ms.upload.median" in result.regressions  # +15%
    same = perf.compare(base, base)
    assert not same.regressions and not same.flagged


def test_paced_results_are_not_compared_with_unpaced_ones() -> None:
    now = perf.build_result({None: [_report(1.0, 0.2)]}, perf.RunSettings(runs=1), "a")
    assert now["settings"]["paced"] is False
    before = {**now, "settings": {k: v for k, v in now["settings"].items() if k != "paced"}}
    result = perf.compare(before, now)
    assert not result.comparable
    assert perf.compare(now, now).comparable


def test_results_from_other_gpus_or_sizes_are_not_compared() -> None:
    base = perf.build_result({None: [_report(1.0, 0.2)]}, perf.RunSettings(runs=1), "a")
    other = dict(base, machine={"gpu": {"name": "GPU Y", "driver": "9"}})
    assert not perf.compare(base, other).comparable
    resized = dict(base, settings={**base["settings"], "actual_size": [3840, 2160]})
    assert not perf.compare(base, resized).comparable


def test_game_args_fix_every_setting() -> None:
    from pathlib import Path  # noqa: PLC0415

    args = perf.RunSettings().game_args(Path("r.json"))
    for flag in ("--frames", "--window", "--vsync", "--pace", "--gpu-debug", "--perf-report"):
        assert flag in args
    assert args[args.index("--vsync") + 1] == "off"
    assert args[args.index("--pace") + 1] == "off"
    assert args[args.index("--wait") + 1] == "spin"
    gate = perf.RunSettings().game_args(Path("r.json"), "Maps/Instances100k")
    assert gate[gate.index("--pace") + 1] == "on"
    assert gate[gate.index("--cpu-cores") + 1] == "performance"
    streaming = perf.RunSettings().game_args(Path("r.json"), perf.VGEO_MAP)
    assert streaming[streaming.index("--pace") + 1] == "on"
    assert "--map" not in args
    with_map = perf.RunSettings().game_args(Path("r.json"), "Maps/Instances1k")
    assert with_map[:2] == ["--map", "Maps/Instances1k"]
    assert perf.slug("NVIDIA GeForce RTX 5060 Ti") == "nvidia-geforce-rtx-5060-ti"


def test_gate_maps_are_prefixed_and_gated() -> None:
    reports: dict[str | None, list[dict[str, Any]]] = {
        None: [_report(0.30, 0.02)],
        "Maps/Instances1k": [_report(0.40, 0.05)],
        "Maps/Instances100k": [_report(0.42, 0.50)],
    }
    result = perf.build_result(reports, perf.RunSettings(runs=1), "a")
    assert result["metrics"]["cpu_frame_ms.median"] == 0.30
    assert result["metrics"]["Instances100k.cpu_frame_ms.median"] == 0.42
    assert result["metrics"]["Instances1k.gpu_pass_ms.upload.median"] == 0.05
    gate = result["gate"]
    assert gate["pass"] and abs(gate["ratio"] - 1.05) < 1e-9
    assert set(result["runs"]) == {"startup", "Maps/Instances1k", "Maps/Instances100k"}

    slow = {**reports, "Maps/Instances100k": [_report(0.50, 0.5)]}
    assert not perf.build_result(slow, perf.RunSettings(runs=1), "b")["gate"]["pass"]  # x1.25
    heavy: dict[str | None, list[dict[str, Any]]] = {
        "Maps/Instances1k": [_report(2.5, 0.1)],
        "Maps/Instances100k": [_report(2.6, 0.1)],
    }
    assert not perf.build_result(heavy, perf.RunSettings(runs=1), "c")["gate"]["pass"]  # > 2 ms


def test_vgeo_map_runs_at_its_settings_and_reports_the_targets() -> None:
    from pathlib import Path  # noqa: PLC0415

    args = perf.RunSettings().game_args(Path("r.json"), perf.VGEO_MAP)
    assert args[args.index("--width") + 1] == "2560"
    interior = perf.RunSettings().game_args(perf.Path("r.json"), "Maps/GIInterior#off")
    assert interior[interior.index("--frames") + 1] == "1440"
    assert interior[interior.index("--gi") + 1] == "off"
    assert args[args.index("--height") + 1] == "1440"
    assert args[args.index("--window") + 1] == "hidden"
    assert args[args.index("--page-pool") + 1] == "6"
    assert perf.VGEO_MAP in perf.RunSettings().maps

    report = _report(1.0, 0.2)
    report["gpu_pass_ms"] = {
        "select-clusters": {"median": 0.5, "p95": 0.6},
        "vis-raster": {"median": 0.25, "p95": 0.3},
        "hzb-build": {"median": 0.25, "p95": 0.3},
        "vis-shade": {"median": 9.0, "p95": 9.0},  # shading: not culling or raster
    }
    report["streaming"] = {
        "catchups": 3,
        "catchup_frames": {"max": 2.0, "median": 2.0},
        "catchup_ms": {"max": 33.0},
    }
    m = perf.metrics(report)
    assert m["vgeo_cull_raster_ms"] == 1.0
    assert m["streaming.catchup_frames.max"] == 2.0
    assert "vgeo_cull_raster_ms" not in perf.metrics(_report(1.0, 0.2)), "no streaming, no vgeo"

    result = perf.build_result(
        {None: [_report(1.0, 0.2)], perf.VGEO_MAP: [report]}, perf.RunSettings(runs=1), "a"
    )
    assert result["vgeo_targets"]["pass"]
    assert result["settings"]["map_runs"][perf.VGEO_MAP]["size"] == [2560, 1440]
    assert result["settings"]["actual_size"] == [1920, 1080], "the startup map's"
    report["streaming"]["catchup_frames"]["max"] = 6.0
    slow = perf.build_result({perf.VGEO_MAP: [report]}, perf.RunSettings(runs=1), "a")
    assert not slow["vgeo_targets"]["pass"]


def test_vt_map_runs_with_a_small_cache_and_reports_the_target() -> None:
    from pathlib import Path  # noqa: PLC0415

    args = perf.RunSettings().game_args(Path("r.json"), perf.VT_MAP)
    assert args[args.index("--vt-cache") + 1] == "32"
    assert args[args.index("--width") + 1] == "2560"
    interior = perf.RunSettings().game_args(perf.Path("r.json"), "Maps/GIInterior#off")
    assert interior[interior.index("--frames") + 1] == "1440"
    assert interior[interior.index("--gi") + 1] == "off"
    report = _report(1.0, 0.2)
    report["gpu_pass_ms"] = {
        "vt-clear": {"median": 0.002, "p95": 0.003},
        "vt-feedback": {"median": 0.004, "p95": 0.005},
        "vis-shade": {"median": 0.2, "p95": 0.2},
    }
    report["vt_streaming"] = {"catchups": 3, "catchup_frames": {"max": 18.0}}
    m = perf.metrics(report)
    assert abs(m["vt_feedback_update_ms"] - 0.006) < 1e-9
    assert m["vt_streaming.catchup_frames.max"] == 18.0
    result = perf.build_result({perf.VT_MAP: [report]}, perf.RunSettings(runs=1), "a")
    assert result["vt_targets"]["pass"]


def test_lab_map_runs_its_shots_and_reports_the_lighting_targets() -> None:
    from pathlib import Path  # noqa: PLC0415

    args = perf.RunSettings().game_args(Path("r.json"), perf.LAB_MAP)
    assert args[args.index("--frames") + 1] == "960", "the four shots"
    report = _report(1.0, 0.2)

    def stats(mean: float, samples: int) -> dict[str, float]:
        return {"mean": mean, "median": mean, "p95": mean, "samples": samples}

    report["gpu_pass_ms_by_label"] = {
        # Shadow invalidation ran in 10 of 100 frames: a tenth of its cost per frame.
        "static": {
            "vsm-mark": stats(0.08, 100),
            "vsm-invalidate": stats(0.5, 10),
            "vis-shade": stats(1.0, 100),
        },
        "rotation": {"vsm-mark": stats(0.1, 100), "vsm-render": stats(0.4, 100)},
        "dusk": {"light-cull": stats(0.6, 100), "vis-shade": stats(0.7, 100)},
    }
    m = perf.metrics(report)
    assert abs(m["lab_static_vsm_ms"] - 0.13) < 1e-9
    assert abs(m["lab_rotation_vsm_ms"] - 0.5) < 1e-9
    assert abs(m["lab_dusk_lights_ms"] - 1.3) < 1e-9
    result = perf.build_result({perf.LAB_MAP: [report]}, perf.RunSettings(runs=1), "a")
    assert result["lab_targets"]["pass"]
    report["gpu_pass_ms_by_label"]["dusk"]["vis-shade"] = stats(1.0, 100)
    slow = perf.build_result({perf.LAB_MAP: [report]}, perf.RunSettings(runs=1), "a")
    assert not slow["lab_targets"]["pass"]


def test_gi_demos_run_per_tier_and_report_the_tier_targets() -> None:
    key = "Maps/GICornell#low"
    assert key in perf.GI_RUNS
    assert perf.map_prefix(key) == "GICornell.low."
    args = perf.RunSettings().game_args(perf.Path("r.json"), key)
    assert args[args.index("--map") + 1] == "Maps/GICornell"
    assert args[args.index("--gi-quality") + 1] == "low"
    assert args[args.index("--gi-screen-probes") + 1] == "off"
    screen = perf.RunSettings().game_args(perf.Path("r.json"), "Maps/GICornell#screen")
    assert screen[screen.index("--gi-screen-probes") + 1] == "on"
    assert args[args.index("--width") + 1] == "2560"
    interior = perf.RunSettings().game_args(perf.Path("r.json"), "Maps/GIInterior#off")
    assert interior[interior.index("--frames") + 1] == "1440"
    assert interior[interior.index("--gi") + 1] == "off"
    outdoor = perf.RunSettings().game_args(perf.Path("r.json"), "Maps/GIOutdoor#medium")
    assert outdoor[outdoor.index("--frames") + 1] == "2880"

    def report(passes: dict[str, float], frame: float) -> dict[str, Any]:
        r = _report(1.0, 0.1)
        r["gpu_pass_ms"] = {
            name: {"median": ms, "p95": ms} for name, ms in {**passes, "frame": frame}.items()
        }
        return r

    reports: dict[str | None, list[dict[str, Any]]] = {
        "Maps/GICornell#low": [report({"gi-trace": 0.2, "gtao": 0.2}, 3.3)],
        "Maps/GICornell#medium": [report({"gi-trace": 0.6, "rt-reflect": 0.5}, 5.6)],
        "Maps/GICornell#screen": [report({"gi-screen-trace": 1.5, "gi-cache-update": 0.5}, 6.0)],
        "Maps/GICornell#off": [report({}, 2.0)],
    }
    result = perf.build_result(reports, perf.RunSettings(), "abc")
    assert result["metrics"]["GICornell.low.gi_passes_ms"] == pytest.approx(0.4)
    assert result["metrics"]["GICornell.gi_low_ms"] == pytest.approx(1.3)
    assert result["metrics"]["GICornell.gi_medium_ms"] == pytest.approx(3.6)
    assert result["metrics"]["GICornell.screen.gi_passes_ms"] == pytest.approx(2.0)
    assert result["metrics"]["GICornell.gi_screen_ms"] == pytest.approx(4.0)
    targets = result["gi_targets"]
    assert targets["demos"]["GICornell"]["low_ms"] == pytest.approx(1.3)
    assert targets["demos"]["GICornell"]["screen_ms"] == pytest.approx(4.0)
    # Low is within 1.5 ms, Medium over 3 ms.
    assert targets["pass"] is False
