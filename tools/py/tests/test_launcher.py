"""`fe launcher`: options become game arguments, scenarios become options, tests are found."""

import json
import re
from pathlib import Path

from fetools import launcher, scenarios
from fetools.launcher import LaunchOptions
from fetools.scenarios import Scenario

ROOT = Path(__file__).resolve().parents[3]
PROJECT = ROOT / "projects" / "SampleGame"
ARGS_RS = ROOT / "engine" / "game" / "src" / "args.rs"


def test_defaults_give_a_short_command_line() -> None:
    args = launcher.game_args(LaunchOptions(map="Maps/Boot"))
    assert args == ["--map", "Maps/Boot", "--width", "1920", "--height", "1080"]


def test_every_toggle_reaches_the_game() -> None:
    o = LaunchOptions(
        map="Maps/VGeoField",
        scene_path="forward",
        shadows=False,
        occlusion=False,
        software_raster=False,
        debug_view="shadows: levels",
        gpu="warp",
        gpu_debug="layer",
        size="1280x720",
        window="borderless",
        vsync=False,
        frames=300,
        perf_report=True,
        extra="--lod-threshold 4",
    )
    args = launcher.game_args(o, Path("perf.json"))
    joined = " ".join(args)
    for part in (
        "--scene-path forward",
        "--shadows off",
        "--occlusion off",
        "--software-raster off",
        "--shadow-debug levels",
        "--gpu warp",
        "--gpu-debug layer",
        "--width 1280 --height 720",
        "--window borderless",
        "--vsync off",
        "--frames 300",
        "--perf-report perf.json",
        "--lod-threshold 4",
    ):
        assert part in joined, part


def test_run_command_goes_through_fe_run() -> None:
    cmd = launcher.run_command(LaunchOptions(map="Maps/Boot", target="standalone"))
    assert cmd[1:4] == ["-m", "fetools", "run"]
    assert cmd[4:9] == ["--target", "standalone", "--config", "development", "--"]
    assert cmd[9:11] == ["--map", "Maps/Boot"]


def test_scenarios_become_toggles_and_reset_the_others() -> None:
    base = LaunchOptions(shadows=False, debug_view="vt: mip", gpu="warp", extra="--x 1")
    o = launcher.apply_scenario(
        base,
        Scenario("s", "t", "Maps/Lights1k", ("--light-debug", "count", "--page-pool", "32")),
    )
    assert o.map == "Maps/Lights1k"
    assert o.debug_view == "lights: count"
    assert o.shadows  # reset: the scenario does not turn it off
    assert o.gpu == "warp"  # kept: not a scenario toggle
    assert o.extra == "--page-pool 32"
    off = launcher.apply_scenario(o, Scenario("s", "t", "M", ("--shadows", "off")))
    assert not off.shadows
    assert off.debug_view == "off"


def test_every_curated_scenario_round_trips_to_its_arguments() -> None:
    """Applying a scenario and building the command gives back exactly its arguments."""
    for s in scenarios.SCENARIOS:
        o = launcher.apply_scenario(LaunchOptions(), s)
        args = launcher.game_args(o)
        # Drop the map and window size the launcher always passes.
        rest = args[6:]
        assert sorted(zip(rest[::2], rest[1::2], strict=True)) == sorted(
            zip(s.args[::2], s.args[1::2], strict=True)
        ), s.id


def test_scenarios_and_debug_views_use_flags_the_game_knows() -> None:
    usage = ARGS_RS.read_text(encoding="utf-8")
    # Match arms: `"--flag" =>`, or several flags joined by `|`.
    known = set(re.findall(r'"(--[a-z-]+)"(?=\s*(?:\||=>))', usage))
    assert "--shadow-debug" in known
    used = {a for s in scenarios.SCENARIOS for a in s.args if a.startswith("--")}
    used |= {v[0] for v in launcher.DEBUG_VIEWS.values() if v}
    assert used <= known, used - known
    maps = {m.name for m in scenarios.discover_maps(PROJECT)}
    assert {s.map for s in scenarios.SCENARIOS} <= maps


def test_maps_tests_and_goldens_are_found() -> None:
    maps = {m.name: m.notes for m in scenarios.discover_maps(PROJECT)}
    assert "Maps/VGeoField" in maps
    assert maps["Maps/VGeoField"]
    goldens = {t.name for t in launcher.golden_tests(PROJECT)}
    assert {"boot", "vgeofield"} <= goldens
    gpu = {t.name: t.detail for t in launcher.gpu_tests(ROOT)}
    assert gpu["shadows"].startswith("Virtual shadow maps")
    cmd = launcher.test_command(launcher.TestEntry("gpu", "shadows"), "cube")
    assert cmd == [
        "cargo", "test", "-p", "fe_gpu_tests", "--test", "shadows", "cube", "--", "--nocapture"
    ]  # fmt: skip
    golden = launcher.test_command(launcher.TestEntry("golden", "boot"))
    assert golden[-4:] == ["golden", "run", "--test", "boot"]


def test_settings_survive_a_round_trip_and_bad_files(tmp_path: Path) -> None:
    path = tmp_path / "launcher.json"
    s = launcher.Settings(LaunchOptions(map="Maps/Boot", frames=5), "boot", "cube", True)
    launcher.save_settings(path, s)
    assert launcher.load_settings(path) == s
    path.write_text('{"options": {"frames": "many", "map": 3, "vsync": false}}')
    loaded = launcher.load_settings(path)
    assert loaded.options.frames == 0 and loaded.options.map == LaunchOptions().map
    assert not loaded.options.vsync
    path.write_text("not json")
    assert launcher.load_settings(path) == launcher.Settings()


def test_perf_summary_lists_the_slowest_passes(tmp_path: Path) -> None:
    path = tmp_path / "perf.json"
    path.write_text(
        json.dumps(
            {
                "cpu_frame_ms": {"median": 0.6, "p95": 0.9},
                "gpu_pass_ms": {
                    "vsm-render": {"median": 0.36, "p95": 0.8},
                    "vis-shade": {"median": 0.48, "p95": 0.6},
                    "scene-upload": {"samples": 0},
                },
            }
        )
    )
    lines = launcher.perf_summary(path)
    assert lines[0].startswith("CPU frame: median 0.60")
    assert "0.84 ms" in lines[1]
    assert "vis-shade" in lines[2] and "vsm-render" in lines[3]
