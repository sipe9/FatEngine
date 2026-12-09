"""Test suites run by `fe test` (docs/TESTING.md)."""

from __future__ import annotations

import json
import os
import re
import shutil
import sys
import tempfile
import time
import uuid
from collections.abc import Callable
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import Any

from fetools import (
    cargo,
    cook,
    dstorage,
    editor_app,
    firewall,
    golden,
    mcpclient,
    package,
    pngdec,
    proc,
    runner,
)
from fetools.buildcfg import BuildSpec, Config, Target
from fetools.errors import FeError
from fetools.paths import staged_root, target_root
from fetools.project import Project
from fetools.report import Report

SMOKE_TICKS = 60
# Smoke runs use a real (hidden) window so the platform layer is exercised without popping up
# windows on developer desktops; one extra run per mode is headless.
WINDOW = ["--window", "hidden"]
HEADLESS = ["--headless"]
SHOT_WIDTH, SHOT_HEIGHT = 640, 360
SHOT_SIZE = ["--width", str(SHOT_WIDTH), "--height", str(SHOT_HEIGHT)]


EXPECTED_TOOLS = frozenset(
    {
        "engine_info",
        "engine_stats",
        "engine_logs",
        "capture_screenshot",
        "gpu_capture",
        "game_state",
        "input_key",
        "input_text",
        "input_mouse_move",
        "input_mouse_button",
        "input_mouse_wheel",
        "input_gamepad",
        "sync_wait_frames",
        "sync_step_mode",
        "sync_step",
        "app_quit",
    }
)
# Centre of SampleGame's Boot input indicator for a SHOT_WIDTH-wide surface at scale 1
# (projects/SampleGame/src/lib.rs, boot_layout: 24 px square, 16 px margin, top-right).
INDICATOR_CENTER = (SHOT_WIDTH - 16 - 12, 16 + 12)


def _check_gpu_capture(summary: dict[str, Any]) -> list[str]:
    """The native GPU capture (D-025) of the frame with the lit indicator: manifest + frame PNG."""
    problems: list[str] = []
    capture_dir = Path(summary.get("dir", ""))
    try:
        if summary.get("passes") != ["overlay"] or "frame" not in summary.get("resources", []):
            problems.append(f"unexpected gpu_capture summary: {summary}")
        manifest = json.loads((capture_dir / "manifest.json").read_text(encoding="utf-8"))
        if manifest.get("format") != "fe-gpu-capture/1" or not manifest.get("passes"):
            problems.append(f"gpu_capture manifest incomplete: {manifest}")
        frame = pngdec.decode((capture_dir / "frame.png").read_bytes())
        if (frame.width, frame.height) != (SHOT_WIDTH, SHOT_HEIGHT):
            problems.append(f"captured frame texture is {frame.width}x{frame.height}")
        elif frame.pixel(*INDICATOR_CENTER)[1] <= 200:
            problems.append(
                f"indicator not lit in the GPU capture: {frame.pixel(*INDICATOR_CENTER)}"
            )
    except (OSError, ValueError, KeyError, FeError) as e:
        problems.append(f"gpu_capture output unreadable in {capture_dir}: {e}")
    finally:
        if capture_dir.name and capture_dir.is_dir():
            shutil.rmtree(capture_dir, ignore_errors=True)
    return problems


def _agent_session(  # noqa: PLR0915 - a linear end-to-end scenario reads best in one place
    report: Report, label: str, *, exe: Path, cwd: Path, scratch: Path, mode: str
) -> None:
    """Drives a game over MCP exactly like an agent: real input → state → screenshot → quit."""
    name = label.replace("/", "-")
    problems: list[str] = []
    try:
        # Headless, but with an explicit WARP device: engine_info must report the GPU.
        agent = runner.launch_agent(
            exe,
            [*HEADLESS, *SHOT_SIZE, "--gpu", "warp"],
            cwd=cwd,
            discovery_path=scratch / f"{name}-agent.json",
            log_path=scratch / f"{name}-agent.log",
        )
    except FeError as e:
        report.add(f"agent: {label} driven over MCP", [str(e)])
        return
    try:
        client = mcpclient.connect(agent.discovery)
        missing = EXPECTED_TOOLS - set(client.list_tools())
        if missing:
            problems.append(f"missing tools: {sorted(missing)}")

        info = client.call_ok("engine_info").json()
        if info.get("mode") != mode or info.get("map", {}).get("name") != "Maps/Boot":
            problems.append(f"unexpected engine_info: {info}")
        gpu_info: dict[str, Any] = info.get("gpu") or {}
        if gpu_info.get("adapter", {}).get("kind") != "software":
            problems.append(f"engine_info does not report the WARP device: {gpu_info}")
        if gpu_info.get("validation", {}).get("errors", -1) != 0:
            problems.append(f"GPU validation errors: {gpu_info.get('validation')}")
        if info.get("presenter") != "d3d12-offscreen":
            problems.append(f"screenshots are not GPU readbacks: presenter {info.get('presenter')}")
        if "gpu self-test passed" not in agent.output():
            problems.append("the startup GPU self-test did not pass on WARP")

        client.call_ok("sync_wait_frames", {"frames": 10})
        stats = client.call_ok("engine_stats").json()
        counters = stats.get("counters", {})
        if stats.get("frames_presented", 0) < 10 or "frame.ticks" not in counters:
            problems.append(f"engine_stats incomplete: {stats}")
        cpu_timing: dict[str, Any] = stats.get("frame_cpu_ms") or {}
        if not cpu_timing.get("p95", -1) >= 0:
            problems.append(f"engine_stats has no frame timing: {stats}")
        gpu_passes: dict[str, Any] = stats.get("gpu_pass_ms") or {}
        if "overlay" not in gpu_passes:
            problems.append(f"engine_stats has no GPU pass timings: {gpu_passes}")

        client.call_ok("sync_step_mode", {"enabled": True})
        client.call_ok("input_key", {"key": "W", "action": "down"})
        client.call_ok("sync_step", {"ticks": 1})
        state = client.call_ok("game_state").json()
        if "W" not in state["echo"]["keys_held"] or not state["indicator_active"]:
            problems.append(f"held W not visible in game state: {state['echo']}")
        shot = pngdec.decode(client.call_ok("capture_screenshot").image_png())
        r, g, _, _ = shot.pixel(*INDICATOR_CENTER)
        if not (g > 200 and r < 120):
            problems.append(f"indicator not lit in screenshot: rgb {shot.pixel(*INDICATOR_CENTER)}")
        problems += _check_gpu_capture(client.call_ok("gpu_capture", {"label": "smoke"}).json())

        client.call_ok("input_key", {"key": "W", "action": "up"})
        client.call_ok(
            "input_gamepad", {"button": "A", "action": "down", "axis": "LeftX", "value": 0.5}
        )
        client.call_ok("sync_step", {"ticks": 1})
        client.call_ok("input_gamepad", {"axis": "RightX", "value": -0.25})
        client.call_ok("input_gamepad", {"axis": "RightY", "value": 0.75})
        client.call_ok("input_gamepad", {"axis": "LeftTrigger", "value": 0.5})
        client.call_ok("sync_step", {"ticks": 1})
        pad = client.call_ok("game_state").json()["echo"]["pad"]
        expected_pad = {
            "buttons_held": ["A"],
            "left_stick": [0.5, 0.0],
            "right_stick": [-0.25, 0.75],
            "left_trigger": 0.5,
        }
        if not pad["connected"] or any(pad.get(k) != v for k, v in expected_pad.items()):
            problems.append(f"gamepad input not reflected: {pad}")
        client.call_ok("input_gamepad", {"button": "A", "action": "up"})
        client.call_ok("input_text", {"text": "hi"})
        client.call_ok("sync_step", {"ticks": 1})
        state = client.call_ok("game_state").json()
        if state["indicator_active"] or not state["echo"]["text"].endswith("hi"):
            problems.append(f"release/text not reflected: {state['echo']}")
        shot = pngdec.decode(client.call_ok("capture_screenshot").image_png())
        if shot.pixel(*INDICATOR_CENTER)[1] > 80:
            problems.append(f"indicator still lit: rgb {shot.pixel(*INDICATOR_CENTER)}")

        try:
            mcpclient.McpClient(agent.discovery.url, None, timeout=10).initialize()
            problems.append("server accepted a request without the token")
        except mcpclient.HttpStatusError as e:
            if e.status != 401:
                problems.append(f"tokenless request got HTTP {e.status}, expected 401")

        client.call_ok("app_quit")
        result = agent.wait(30)
        if result.returncode != 0 or 'reason="automation"' not in result.output:
            problems.append(f"quit over MCP failed (exit {result.returncode})")
        if agent.discovery_path.exists():
            problems.append("discovery file not removed on shutdown")
    except FeError as e:
        problems.append(str(e))
    finally:
        agent.kill()
    report.add(f"agent: {label} driven over MCP (input -> state -> screenshot -> quit)", problems)


def _agent_observe_tier(report: Report, label: str, exe: Path, cwd: Path, scratch: Path) -> None:
    """An observe-tier session may look but not touch."""
    name = label.replace("/", "-")
    problems: list[str] = []
    try:
        agent = runner.launch_agent(
            exe,
            [*HEADLESS, "--agent-tier", "observe"],
            cwd=cwd,
            discovery_path=scratch / f"{name}-observe.json",
            log_path=scratch / f"{name}-observe.log",
        )
    except FeError as e:
        report.add(f"agent: {label} observe tier", [str(e)])
        return
    try:
        client = mcpclient.connect(agent.discovery)
        client.call_ok("engine_info")
        denied = client.call("input_key", {"key": "W"})
        if not denied.is_error or "tier" not in denied.text():
            problems.append("observe tier was allowed to inject input")
        if not client.call("app_quit").is_error:
            problems.append("observe tier was allowed to quit the game")
    except FeError as e:
        problems.append(str(e))
    finally:
        agent.kill()
    report.add(f"agent: {label} observe tier cannot inject input or quit", problems)


BROKER_TOOLS = frozenset(
    {
        "fe_build",
        "fe_cook",
        "fe_package",
        "fe_launch",
        "fe_instances",
        "fe_attach",
        "fe_stop",
        "fe_game_call",
    }
)


def broker_suite(ctx: Context, report: Report) -> None:  # noqa: PLR0915 - linear scenario
    """`fe mcp` end to end over stdio, as an MCP host (e.g. Claude Code) uses it."""
    from fetools.broker import AGENTS_DIR  # noqa: PLC0415 - MCP SDK only for this suite

    problems: list[str] = []
    client = mcpclient.StdioMcpClient(
        [sys.executable, "-m", "fetools", "mcp", "--project", ctx.project.name],
        cwd=ctx.root,
        timeout=900,
    )
    external: runner.AgentProcess | None = None
    try:
        client.initialize()
        missing = BROKER_TOOLS - set(client.list_tools())
        if missing:
            problems.append(f"broker tools missing: {sorted(missing)}")

        launched = client.call_ok(
            "fe_launch",
            {"mode": "packaged", "headless": True, "width": SHOT_WIDTH, "height": SHOT_HEIGHT},
        ).json()
        instance = str(launched["instance"])
        if not any(
            n.get("method") == "notifications/tools/list_changed" for n in client.notifications
        ):
            problems.append("no tools/list_changed notification after fe_launch")
        if not set(client.list_tools()) >= EXPECTED_TOOLS:
            problems.append("instance tools are not proxied after fe_launch")

        info = client.call_ok("engine_info").json()
        if info.get("mode") != "packaged":
            problems.append(f"proxied engine_info: {info}")
        client.call_ok("sync_step_mode", {"enabled": True})
        client.call_ok("input_key", {"key": "W", "action": "down", "instance": instance})
        client.call_ok("sync_step", {"ticks": 1})
        shot = pngdec.decode(client.call_ok("capture_screenshot").image_png())
        if shot.pixel(*INDICATOR_CENTER)[1] <= 200:
            problems.append("proxied screenshot does not show the held key")
        via_generic = client.call_ok("fe_game_call", {"tool": "game_state"}).json()
        if not via_generic.get("indicator_active"):
            problems.append(f"fe_game_call game_state: {via_generic}")

        # A game started elsewhere (default discovery directory) can be found and attached.
        editor = cargo.build(
            BuildSpec(Target.EDITOR, Config.DEVELOPMENT), ctx.project, ctx.target_root
        )
        # Unique per run: overlapping broker suites must not see each other's discovery file.
        discovery = (
            AGENTS_DIR / f"{ctx.project.name}-broker-test-{os.getpid()}-{uuid.uuid4().hex}.json"
        )
        with tempfile.TemporaryDirectory(prefix="fe-broker-") as scratch:
            external = runner.launch_agent(
                editor,
                [*HEADLESS],
                cwd=Path(scratch),
                discovery_path=discovery,
                log_path=Path(scratch) / "external.log",
            )
            try:
                listed = client.call_ok("fe_instances").json()
                available = [a["pid"] for a in listed["available"]]
                if external.discovery.pid not in available:
                    problems.append(f"external instance not discoverable: {listed}")
                attached = client.call_ok("fe_attach", {"pid": external.discovery.pid}).json()
                info = client.call_ok("engine_info", {"instance": attached["instance"]}).json()
                if info["mode"] != "editor-standalone":
                    problems.append(f"attached instance reports mode {info['mode']}")
                client.call_ok("fe_stop", {"instance": attached["instance"]})
                external.wait(30)
            finally:
                # Inside the temporary directory's lifetime: the child must release its log
                # before the directory is removed, or cleanup errors mask the real failure.
                external.kill()
                discovery.unlink(missing_ok=True)
                external = None

        client.call_ok("fe_stop", {"instance": instance})
        listed = client.call_ok("fe_instances").json()
        if listed["attached"]:
            problems.append(f"instances left after fe_stop: {listed['attached']}")
        orphan = client.call("engine_info")
        if not orphan.is_error or "no instance" not in orphan.text():
            problems.append("game tool without an instance should fail clearly")
    except FeError as e:
        problems.append(str(e))
    finally:
        if external is not None:
            external.kill()
        if client.close() != 0:
            problems.append("broker did not exit cleanly when stdin closed")
    report.add(
        "broker: fe mcp launches, proxies, attaches and stops instances over stdio", problems
    )


def replays_dir(project: Project) -> Path:
    """Committed regression recordings of a project."""
    return project.dir / "Tests" / "replays"


def record_agent_session(exe: Path, cwd: Path, scratch: Path, path: Path) -> None:
    """Records a session driven over MCP like an agent: keys, text, mouse, wheel."""
    agent = runner.launch_agent(
        exe,
        [*HEADLESS, *SHOT_SIZE, "--record", str(path)],
        cwd=cwd,
        discovery_path=scratch / "record-agent.json",
        log_path=scratch / "record-agent.log",
    )
    try:
        client = mcpclient.connect(agent.discovery)
        client.call_ok("sync_step_mode", {"enabled": True})
        steps: list[tuple[str, dict[str, Any]]] = [
            ("input_key", {"key": "W", "action": "down"}),
            ("sync_step", {"ticks": 5}),
            ("input_text", {"text": "hi"}),
            ("sync_step", {"ticks": 3}),
            ("input_key", {"key": "W", "action": "up"}),
            ("input_mouse_move", {"x": 100, "y": 80}),
            ("input_mouse_button", {"button": "left", "hold_frames": 2}),
            ("sync_step", {"ticks": 10}),
            ("input_mouse_wheel", {"delta": 2.0}),
            (
                "input_gamepad",
                {"button": "X", "hold_frames": 3, "axis": "RightTrigger", "value": 0.75},
            ),
            ("input_gamepad", {"axis": "RightX", "value": 0.5}),
            ("sync_step", {"ticks": 4}),
            ("input_key", {"key": "Space"}),
            ("sync_step", {"ticks": 4}),
        ]
        for tool, args in steps:
            client.call_ok(tool, args)
        client.call_ok("app_quit")
        result = agent.wait(30)
        if result.returncode != 0 or not path.is_file():
            raise FeError(f"recording failed (exit {result.returncode})")
    finally:
        agent.kill()


def _replay_problems(
    exe: Path, cwd: Path, recording: Path, *, expect_divergence: bool
) -> list[str]:
    result = runner.run_game(exe, [*HEADLESS, "--replay", str(recording)], cwd=cwd)
    if expect_divergence:
        return runner.failure_problems(
            result, exit_code=runner.EXIT_REPLAY_MISMATCH, needle="diverged"
        )
    problems: list[str] = []
    if result.returncode != 0 or "replay verified" not in result.output:
        lines = [ln for ln in result.output.splitlines() if "replay" in ln][-2:]
        problems.append(f"replay failed (exit {result.returncode}): {' | '.join(lines)}")
    return problems


def _tampered(recording: Path, out: Path) -> Path:
    """A copy whose recorded typed text differs: the simulation (and checkpoints) must diverge."""
    data = json.loads(recording.read_text(encoding="utf-8"))
    for entry in data["inputs"]:
        if entry["command"].get("text"):
            entry["command"]["text"] = "xx"
            break
    else:
        raise FeError("recording has no text input to tamper with")
    out.write_text(json.dumps(data), encoding="utf-8")
    return out


# Committed regression replays and the scripted session that (re)creates each of them.
COMMITTED_REPLAYS = {"boot_input.fereplay": record_agent_session}


def update_committed_replays(ctx: Context, report: Report) -> None:
    """Re-records committed replays (after an intentional change to simulation/checkpoints),
    then verifies them in both run modes."""
    editor = cargo.build(BuildSpec(Target.EDITOR, Config.DEVELOPMENT), ctx.project, ctx.target_root)
    target_dir = replays_dir(ctx.project)
    target_dir.mkdir(parents=True, exist_ok=True)
    for name, record in COMMITTED_REPLAYS.items():
        with tempfile.TemporaryDirectory(prefix="fe-rerecord-") as scratch:
            try:
                record(editor, Path(scratch), Path(scratch), target_dir / name)
                report.add(f"replay: re-recorded {name}", [])
            except FeError as e:
                report.add(f"replay: re-recorded {name}", [str(e)])
    replay_suite(ctx, report, sorted(target_dir.glob("*.fereplay")))


def replay_suite(ctx: Context, report: Report, files: list[Path] | None = None) -> None:
    """Record → replay across run modes → detect tampering; replay committed recordings."""
    editor = cargo.build(BuildSpec(Target.EDITOR, Config.DEVELOPMENT), ctx.project, ctx.target_root)
    staged, exe_name = package_build(ctx, Config.TEST)
    with tempfile.TemporaryDirectory(prefix="fe-replay-") as scratch_dir:
        scratch = Path(scratch_dir)
        packaged = runner.isolated_copy(staged, scratch)
        packaged_exe = packaged / exe_name
        runs = [("editor-standalone", editor, scratch), ("packaged", packaged_exe, packaged)]

        if files is None:
            recording = scratch / "agent-session.fereplay"
            try:
                record_agent_session(editor, scratch, scratch, recording)
                report.add("replay: agent session recorded over MCP", [])
            except FeError as e:
                report.add("replay: agent session recorded over MCP", [str(e)])
                return
            for mode, exe, cwd in runs:
                report.add(
                    f"replay: editor-standalone recording verifies in {mode}",
                    _replay_problems(exe, cwd, recording, expect_divergence=False),
                )
            tampered = _tampered(recording, scratch / "tampered.fereplay")
            report.add(
                "replay: tampered input is detected as a divergence",
                _replay_problems(editor, scratch, tampered, expect_divergence=True),
            )
            committed = sorted(replays_dir(ctx.project).glob("*.fereplay"))
        else:
            committed = files

        for recording in committed:
            for mode, exe, cwd in runs:
                report.add(
                    f"replay: {recording.name} verifies in {mode}",
                    _replay_problems(exe, cwd, recording, expect_divergence=False),
                )


# Expected process exit codes per crash kind (Windows NTSTATUS for native crashes).
CRASH_EXIT_CODES = {
    "panic": runner.EXIT_CRASH,
    "access-violation": 0xC0000005,
    "stack-overflow": 0xC00000FD,
}


def _crash_report_problems(report_dir: Path, kind: str, mode: str) -> list[str]:
    reports = [p for p in report_dir.iterdir() if p.is_dir()] if report_dir.is_dir() else []
    if len(reports) != 1:
        return [f"expected one crash report, found {len(reports)}"]
    problems: list[str] = []
    crash = json.loads((reports[0] / "crash.json").read_text(encoding="utf-8"))
    expected_kind = "panic" if kind == "panic" else "exception"
    if crash.get("format") != "fe.crash" or crash.get("kind") != expected_kind:
        problems.append(f"crash.json kind {crash.get('kind')!r}, expected {expected_kind!r}")
    context = crash.get("context", {})
    if context.get("mode") != mode or context.get("map") != "Maps/Boot":
        problems.append(f"crash context incomplete: {context}")
    if not any("map loaded" in line for line in crash.get("recent_log", [])):
        problems.append("crash report lacks the recent log")
    if kind == "panic" and "deliberate panic" not in crash.get("panic", {}).get("message", ""):
        problems.append("panic message missing")
    if kind != "panic":
        code = crash.get("exception", {}).get("code")
        if code != f"0x{CRASH_EXIT_CODES[kind]:08X}":
            problems.append(f"exception code {code}")
    dump = reports[0] / "minidump.dmp"
    if not dump.is_file() or dump.read_bytes()[:4] != b"MDMP":
        problems.append(f"no valid minidump ({crash.get('minidump_error')})")
    return problems


def _crash_tests(
    report: Report, label: str, *, exe: Path, cwd: Path, scratch: Path, mode: str
) -> None:
    """Deliberate crashes in child processes must each leave a complete crash report."""
    for kind, exit_code in CRASH_EXIT_CODES.items():
        crash_dir = scratch / f"crashes-{label.replace('/', '-')}-{kind}"
        result = runner.run_game(
            exe, [*HEADLESS, "--crash-dir", str(crash_dir), "--crash-test", kind], cwd=cwd
        )
        problems: list[str] = []
        if result.returncode != exit_code:
            problems.append(
                f"exit code 0x{result.returncode & 0xFFFFFFFF:08X}, expected 0x{exit_code:08X}"
            )
        problems += _crash_report_problems(crash_dir, kind, mode)
        report.add(f"crash: {label} {kind} writes a minidump + crash.json", problems)


def _shot_args(path: Path) -> list[str]:
    return ["--screenshot-on-exit", str(path)]


def _screenshot_problems(path: Path) -> list[str]:
    size = runner.png_size(path)
    if size is None:
        return [f"no valid screenshot at {path.name}"]
    if size != (SHOT_WIDTH, SHOT_HEIGHT):
        return [f"screenshot is {size[0]}x{size[1]}, expected {SHOT_WIDTH}x{SHOT_HEIGHT}"]
    return []


class Mode(StrEnum):
    EDITOR_STANDALONE = "editor-standalone"
    PACKAGED = "packaged"
    ALL = "all"


@dataclass(frozen=True)
class Context:
    root: Path
    project: Project

    @property
    def target_root(self) -> Path:
        return target_root(self.root)

    @property
    def staged_root(self) -> Path:
        return staged_root(self.root)


# `cfg(feature = ...)`, `cfg!(not(feature = ...))`, `cfg_attr(any(test, feature = ...), ...)`.
_FEATURE_CFG = re.compile(r"cfg(?:_attr)?!?\([^\]\n]*\bfeature\s*=")
_PACKAGE_NAME = re.compile(r'^name\s*=\s*"([^"]+)"', re.MULTILINE)


def feature_gated_packages(root: Path) -> list[str]:
    """Workspace crates whose Rust sources test a Cargo feature (`cfg(feature = ...)`): the
    only ones whose behaviour changes with `--all-features`."""
    packages: set[str] = set()
    for manifest in sorted([*root.glob("engine/*/Cargo.toml"), *root.glob("tools/*/Cargo.toml")]):
        crate = manifest.parent
        sources = [*crate.glob("src/**/*.rs"), *crate.glob("tests/**/*.rs")]
        if any(_FEATURE_CFG.search(s.read_text(encoding="utf-8")) for s in sources):
            name = _PACKAGE_NAME.search(manifest.read_text(encoding="utf-8"))
            if name:
                packages.add(name.group(1))
    return sorted(packages)


# The GPU tests (the `fe_gpu_tests` crate) render on WARP, on the CPU: about 13 minutes run one
# binary after another. They run as parallel processes (GPU_TEST_JOBS, the slowest first), and
# `fe ci --quick` runs them only when the change could affect them (RENDER_PATHS); the full
# sweep always runs them.
GPU_TESTS_PACKAGE = "fe_gpu_tests"
GPU_TEST_JOBS = 8
# Started first so they do not finish last alone (slowest first, from a 2026-12-04 run).
GPU_TESTS_SLOWEST = ("gi_probes", "gi_clipmap", "scene", "vtex", "rt_hit", "lighting")
# Lines of a failed GPU test binary's output to show (validation warnings make it long).
GPU_FAILURE_LINES = 150
# Paths (relative to the repository, `/`-separated prefixes) whose changes can change what the
# GPU tests see: the renderer, the RHI, the math, shaders and their tooling, virtual geometry
# builds, the reference, the tests, and the workspace manifest or toolchain. `Cargo.lock` counts
# only when an external package changes (`lock_bumps_packages`): a crate gaining a dependency
# on another of ours changes the lock too.
RENDER_PATHS = (
    "engine/math/",
    "engine/render/",
    "engine/rhi/",
    "engine/rhi_d3d12/",
    "engine/gpu_types/",
    "engine/gpu_types_derive/",
    "engine/content/Shaders/",
    "tools/gpu/",
    "tools/gpu_tests/",
    "tools/ref/",
    "tools/shader/",
    "tools/vgeo_build/",
    "Cargo.toml",
    "rust-toolchain.toml",
)


def _diff_from_upstream(root: Path, *args: str) -> str | None:
    """`git diff <upstream> <args>`, or against HEAD without an upstream; None when git fails."""
    for rev in ("@{upstream}", "HEAD"):
        diff = proc.capture(["git", "-C", str(root), "diff", rev, *args])
        if diff.returncode == 0:
            return diff.stdout
    return None


def changed_paths(root: Path) -> list[str] | None:
    """Files that differ from the upstream branch (committed or not, and untracked ones), or
    from HEAD without an upstream; None when git cannot say (callers then assume anything
    changed)."""
    names = _diff_from_upstream(root, "--name-only")
    untracked = proc.capture(["git", "-C", str(root), "ls-files", "--others", "--exclude-standard"])
    if names is None or untracked.returncode != 0:
        return None
    return sorted({*names.split("\n"), *untracked.stdout.split("\n")} - {""})


def lock_bumps_packages(diff: str) -> bool:
    """A `Cargo.lock` diff adds, removes or moves a package (a `version`, `source` or
    `checksum` line changed), rather than only editing our crates' dependency lists."""
    for line in diff.splitlines():
        if line.startswith(("+++", "---")) or not line.startswith(("+", "-")):
            continue
        if line[1:].lstrip().startswith(("version = ", "source = ", "checksum = ")):
            return True
    return False


def touches_rendering(paths: list[str] | None, lock_diff: str | None = "") -> bool:
    """Any of `paths` (None: unknown) can affect the GPU tests; `lock_diff` is the
    `Cargo.lock` diff when the lock is among them (None: unknown)."""
    if paths is None or any(p.startswith(RENDER_PATHS) for p in paths):
        return True
    return "Cargo.lock" in paths and (lock_diff is None or lock_bumps_packages(lock_diff))


def slowest_first(names: list[str]) -> list[str]:
    """`names` with GPU_TESTS_SLOWEST first, in that order, then the rest as they were."""
    rank = {n: i for i, n in enumerate(GPU_TESTS_SLOWEST)}
    return sorted(names, key=lambda n: rank.get(n, len(rank)))


def cargo_test_executables(stdout: str) -> dict[str, Path]:
    """Integration test binaries by name, from `cargo test --no-run --message-format=json`."""
    found: dict[str, Path] = {}
    for line in stdout.splitlines():
        try:
            message: dict[str, Any] = json.loads(line)
        except json.JSONDecodeError:
            continue
        target: dict[str, Any] = message.get("target") or {}
        executable = message.get("executable")
        if executable and target.get("kind") == ["test"]:
            found[str(target["name"])] = Path(str(executable))
    return found


def gpu_tests(ctx: Context, report: Report) -> None:
    """Builds the GPU test binaries, then runs them GPU_TEST_JOBS at a time."""
    label = "rust: GPU tests (WARP)"
    manifest = ctx.root / "Cargo.toml"
    build = proc.capture(
        [
            "cargo",
            "test",
            "--no-run",
            "--message-format=json-render-diagnostics",
            "--manifest-path",
            str(manifest),
            "-p",
            GPU_TESTS_PACKAGE,
        ]
    )
    if build.returncode != 0:
        sys.stderr.write(build.stderr)
        report.add(label, [f"build failed (exit code {build.returncode})"])
        return
    exes = cargo_test_executables(build.stdout)
    cwd = ctx.root / "tools" / "gpu_tests"

    def run(name: str) -> tuple[str, int, str, float]:
        started = time.monotonic()
        done = proc.capture([str(exes[name])], cwd=cwd)
        seconds = time.monotonic() - started
        print(f"         {name}: exit {done.returncode} ({seconds:.1f} s)", flush=True)
        return name, done.returncode, done.stdout + done.stderr, seconds

    from concurrent.futures import ThreadPoolExecutor  # noqa: PLC0415

    with ThreadPoolExecutor(GPU_TEST_JOBS) as pool:
        results = list(pool.map(run, slowest_first(sorted(exes))))
    problems: list[str] = []
    for name, code, output, _ in results:
        if code != 0:
            tail = output.splitlines()[-GPU_FAILURE_LINES:]
            sys.stderr.write(f"--- {name} (last {len(tail)} lines) ---\n" + "\n".join(tail) + "\n")
            problems.append(f"{name}: exit code {code}")
    report.add(f"{label}: {len(results)} binaries, {GPU_TEST_JOBS} at a time", problems)


def unit(ctx: Context, report: Report, *, quick: bool = False) -> None:
    """Rust unit tests (engine with/without editor code paths, game project) and Python tests.

    The whole workspace runs once with default features (packaged code paths), the GPU tests
    on their own in parallel ([`gpu_tests`]; with `quick`, only after render-side changes).
    Only crates with feature-gated code run again with every feature (editor code paths): the
    rest behave the same."""
    engine = ctx.root / "Cargo.toml"
    report.check(
        "rust: engine workspace (packaged code paths) but the GPU tests",
        proc.run(
            [
                "cargo",
                "test",
                "--manifest-path",
                str(engine),
                "--workspace",
                "--exclude",
                GPU_TESTS_PACKAGE,
            ]
        ),
    )
    paths = changed_paths(ctx.root) if quick else None
    lock = (
        _diff_from_upstream(ctx.root, "--", "Cargo.lock") if paths and "Cargo.lock" in paths else ""
    )
    if quick and not touches_rendering(paths, lock):
        report.add("rust: GPU tests skipped (nothing render-side changed; fe ci runs them)", [])
    else:
        gpu_tests(ctx, report)
    gated = feature_gated_packages(ctx.root)
    report.check(
        f"rust: feature-gated crates, all features (editor code paths: {', '.join(gated)})",
        proc.run(
            [
                "cargo",
                "test",
                "--all-features",
                "--manifest-path",
                str(engine),
                *(arg for p in gated for arg in ("-p", p)),
            ]
        ),
    )
    spec = BuildSpec(Target.EDITOR, Config.DEBUG)
    report.check(
        f"rust: {ctx.project.name}",
        proc.run(
            [
                "cargo",
                "test",
                "--manifest-path",
                str(ctx.project.manifest),
                "--target-dir",
                str(spec.target_dir(ctx.target_root)),
                *spec.feature_args(),
            ]
        ),
    )
    report.check(
        "python: fetools",
        proc.run([sys.executable, "-m", "pytest", str(ctx.root / "tools" / "py" / "tests")]),
    )


def firewall_suite(ctx: Context, report: Report) -> None:
    """No editor/tool crates in any packaged config; no automation crates in shipping."""
    for config in Config:
        spec = BuildSpec(Target.STANDALONE, config)
        result = proc.capture(cargo.tree_command(spec, ctx.project))
        if result.returncode != 0:
            report.add(f"firewall: packaged/{config.value}", [result.stderr.strip()])
            continue
        crates = firewall.parse_cargo_tree(result.stdout)
        found = firewall.violations(crates, spec)
        report.add(
            f"firewall: packaged/{config.value}",
            [f"forbidden crate linked: {c}" for c in found],
        )

    # Guard against a vacuous check: the editor build must contain the tool crate.
    editor = BuildSpec(Target.EDITOR, Config.DEVELOPMENT)
    result = proc.capture(cargo.tree_command(editor, ctx.project))
    crates = firewall.parse_cargo_tree(result.stdout)
    report.add(
        "firewall: editor build links fe_cook (check is not vacuous)",
        [] if "fe_cook" in crates else ["fe_cook missing from the editor build graph"],
    )


def smoke(ctx: Context, report: Report, mode: Mode) -> None:
    """Boot the game in each run mode and check clean exits and clean failures; drive the
    editor's UI."""
    _smoke_editor_app(ctx, report)
    editor_sig = packaged_sig = None
    if mode in (Mode.EDITOR_STANDALONE, Mode.ALL):
        editor_sig = _smoke_editor_standalone(ctx, report)
    if mode in (Mode.PACKAGED, Mode.ALL):
        packaged_sig = _smoke_packaged(ctx, report, Config.TEST)
        _smoke_packaged(ctx, report, Config.SHIPPING)
    if mode is Mode.ALL:
        # Parity: cook-on-the-fly and the packaged build must load identical content.
        problems: list[str] = []
        if editor_sig is None or packaged_sig is None:
            problems.append("a run mode did not report its startup map")
        elif editor_sig != packaged_sig:
            problems.append(f"editor-standalone: {editor_sig}")
            problems.append(f"packaged:          {packaged_sig}")
        report.add(
            "smoke: parity: editor-standalone and packaged load the same map and shader bytecode",
            problems,
        )


def _smoke_editor_app(ctx: Context, report: Report) -> None:
    """fe-editor drives its own UI through a scenario (on a copy of the content). The report
    and a screenshot are kept in test-results/fe-editor."""
    out = ctx.root / "test-results" / "fe-editor"
    out.mkdir(parents=True, exist_ok=True)
    problems = editor_app.smoke_problems(ctx.root, ctx.project.dir, out)
    name = (
        "smoke: fe-editor drives its UI: open a map, edit, reload the UI, undo, redo, save, a "
        "refused edit (D-018)"
    )
    if problems is None:
        print(f"[skip] {name}: the WebView2 runtime is not installed (required in CI)", flush=True)
    else:
        report.add(name, problems)


REQUIRED_SHADERS = (
    "Engine/Shaders/Fill",
    "Engine/Shaders/Overlay",
    "Engine/Shaders/Test/LayoutProbe",
)


def _shader_problems(output: str) -> list[str]:
    """Every engine shader library must load at startup."""
    loaded = {s.split(":")[0] for s in runner.shader_signatures(output)}
    missing = [name for name in REQUIRED_SHADERS if name not in loaded]
    return [f"shader libraries not loaded: {missing}"] if missing else []


def _libraries(client: mcpclient.McpClient) -> dict[str, dict[str, Any]]:
    info = client.call_ok("engine_info").json()
    libraries: list[dict[str, Any]] = info.get("shaders", {}).get("libraries", [])
    return {str(lib.get("name")): lib for lib in libraries}


def _fill_library(client: mcpclient.McpClient) -> dict[str, Any]:
    libraries = _libraries(client)
    if "Engine/Shaders/Fill" not in libraries:
        raise FeError(f"Engine/Shaders/Fill missing from engine_info: {sorted(libraries)}")
    return libraries["Engine/Shaders/Fill"]


def _wait_for(client: mcpclient.McpClient, done: Callable[[], bool], seconds: float) -> bool:
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if done():
            return True
        client.call_ok("sync_wait_frames", {"frames": 5})
    return done()


def _reload_rename_and_delete(
    client: mcpclient.McpClient, engine: Path, original: str
) -> list[str]:
    """Hot reload of library-level changes: a renamed feature (same bytecode) and a deleted
    asset must both show up in the running game."""
    problems: list[str] = []
    source = engine / "Shaders" / "Fill.hlsl"
    # Renaming a feature (descriptor + HLSL) keeps the bytecode but changes the library.
    descriptor = engine / "Shaders" / "Fill.fshader"
    source.write_text(original.replace("FILL_SQUARES", "FILL_SQUARED"))
    descriptor.write_text(
        descriptor.read_text(encoding="utf-8").replace("FILL_SQUARES", "FILL_SQUARED")
    )
    renamed = lambda: _fill_library(client).get("features") == ["FILL_SQUARED"]  # noqa: E731
    if not _wait_for(client, renamed, 30):
        problems.append(f"renamed feature not reported: {_fill_library(client)}")

    # Deleting a shader asset removes its library from the running game.
    (engine / "Shaders" / "Test" / "LayoutProbe.fshader").unlink()
    probe = "Engine/Shaders/Test/LayoutProbe"
    if not _wait_for(client, lambda: probe not in _libraries(client), 30):
        problems.append(f"deleted library still registered: {sorted(_libraries(client))}")

    return problems


def _shader_hot_reload(ctx: Context, report: Report, *, exe: Path, cwd: Path) -> None:
    """Editor builds recompile edited shaders while running, keep the old version when an edit
    does not compile, and pick up the fix (engine content copied to a scratch dir)."""
    label = (
        "shaders: editor-standalone hot reloads edits, renames and deletions and survives "
        "broken shaders"
    )
    engine = cwd / "engine-content"
    shutil.copytree(ctx.root / "engine" / "content", engine)
    source = engine / "Shaders" / "Fill.hlsl"
    original = source.read_text(encoding="utf-8")
    needle = "params.base + id.x * params.stride);"
    problems: list[str] = []
    try:
        # With a (WARP) GPU: reloaded libraries must also rebuild their pipelines.
        agent = runner.launch_agent(
            exe,
            [*HEADLESS, "--gpu", "warp"],
            cwd=cwd,
            discovery_path=cwd / "hot-reload-agent.json",
            log_path=cwd / "hot-reload-agent.log",
            env_extra={"FE_ENGINE_CONTENT_DIR": str(engine)},
        )
    except FeError as e:
        report.add(label, [str(e)])
        return
    try:
        client = mcpclient.connect(agent.discovery)
        before = _fill_library(client)
        if before.get("generation") != 0:
            problems.append(f"unexpected initial state: {before}")

        source.write_text(original.replace(needle, "params.base + id.x * params.stride * 2u);"))
        if not _wait_for(client, lambda: _fill_library(client).get("generation") == 1, 30):
            problems.append(f"edit not reloaded: {_fill_library(client)}")
        elif _fill_library(client).get("digest") == before.get("digest"):
            problems.append("reloaded library has the old bytecode")
        rebuilt = "pipelines rebuilt library=Engine/Shaders/Fill"
        if not _wait_for(client, lambda: rebuilt in agent.output(), 30):
            problems.append("the reloaded library's pipeline was not rebuilt")

        source.write_text(original + "\nflaot broken;\n")
        if not _wait_for(client, lambda: "shader hot reload failed" in agent.output(), 30):
            problems.append("a broken shader edit was not reported")
        if _fill_library(client).get("generation") != 1:
            problems.append("a broken edit replaced the working library")

        source.write_text(original)
        if not _wait_for(client, lambda: _fill_library(client).get("generation") == 2, 30):
            problems.append(f"fixed shader not reloaded: {_fill_library(client)}")
        elif _fill_library(client).get("digest") != before.get("digest"):
            problems.append("restored source does not give the original bytecode")

        problems += _reload_rename_and_delete(client, engine, original)

        client.call_ok("app_quit")
        result = agent.wait(30)
        if result.returncode != 0:
            problems.append(f"exit code {result.returncode} after hot reload")
    except FeError as e:
        problems.append(str(e))
    finally:
        agent.kill()
    report.add(label, problems)


def _assets_report(client: mcpclient.McpClient) -> dict[str, Any]:
    info = client.call_ok("engine_info").json()
    assets: dict[str, Any] = info.get("assets") or {}
    return assets


def _reddish_pixels(client: mcpclient.McpClient) -> int:
    shot = pngdec.decode(client.call_ok("capture_screenshot").image_png())
    count = 0
    for y in range(0, shot.height, 2):
        for x in range(0, shot.width, 2):
            r, g, b, _ = shot.pixel(x, y)
            if r > g + 60 and r > b + 60:
                count += 1
    return count


def _scratch_project(ctx: Context, dest: Path) -> Path:
    """A copy of the project's data (config, content, project file) under `dest`."""
    # The project file is named after its directory.
    project = dest / ctx.project.dir.name
    for item in ("Config", "Content"):
        shutil.copytree(ctx.project.dir / item, project / item)
    for fproject in ctx.project.dir.glob("*.fproject"):
        shutil.copy2(fproject, project / fproject.name)
    return project


def _material_edits(
    client: mcpclient.McpClient, agent: runner.AgentProcess, material: Path
) -> list[str]:
    """Edits, breaks and restores `material` in a running game, checking each reload."""
    problems: list[str] = []
    original = material.read_text(encoding="utf-8")
    doc = json.loads(original)

    def last() -> dict[str, Any]:
        return _assets_report(client).get("last") or {}

    def reloads(n: int) -> Callable[[], bool]:
        return lambda: _assets_report(client).get("reloads") == n

    def fixed() -> bool:
        return last().get("materials") == 1 and not last().get("failed")

    client.call_ok("sync_wait_frames", {"frames": 5})
    red_before = _reddish_pixels(client)
    # A glowing red helmet: visible from any point of the camera's orbit.
    doc["base_color"] = [1.0, 0.0, 0.0, 1.0]
    doc["emissive"] = [1.0, 0.0, 0.0]
    material.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")
    if not _wait_for(client, reloads(1), 30):
        problems.append(f"material edit not reloaded: {_assets_report(client)}")
    elif last().get("materials") != 1:
        problems.append(f"expected one material reloaded: {_assets_report(client)}")
    else:
        client.call_ok("sync_wait_frames", {"frames": 5})
        red_after = _reddish_pixels(client)
        if red_after < red_before + 200:
            problems.append(
                f"the reloaded material does not show: {red_before} -> {red_after} red pixels"
            )

    broken = dict(doc, alpha_mode="sparkly")
    material.write_text(json.dumps(broken, indent=2) + "\n", encoding="utf-8")
    if not _wait_for(client, lambda: bool(last().get("failed")), 30):
        problems.append(f"a broken material edit was not reported: {_assets_report(client)}")
    elif "hot reload failed, keeping the previous version" not in agent.output():
        problems.append("the broken edit was not logged")

    material.write_text(original, encoding="utf-8")
    if not _wait_for(client, fixed, 30):
        problems.append(f"the fixed material was not reloaded: {_assets_report(client)}")
    return problems


def _asset_hot_reload(ctx: Context, report: Report, *, exe: Path, cwd: Path) -> None:
    """Editor builds swap edited assets into the running map: a material edit reloads and shows
    on screen, a broken edit is reported and keeps the previous version, the fix reloads (a
    scratch copy of the project's content, `Maps/Meshes`)."""
    label = (
        "assets: editor-standalone hot reloads an edited material into the running map and "
        "survives a broken edit"
    )
    project = _scratch_project(ctx, cwd / "hot-reload")
    material = project / "Content" / "Imported" / "Helmet" / "Materials" / "Base.fmat"
    problems: list[str] = []
    try:
        agent = runner.launch_agent(
            exe,
            [
                *HEADLESS,
                *SHOT_SIZE,
                "--gpu",
                "warp",
                "--project",
                str(project),
                "--map",
                "Maps/Meshes",
            ],
            cwd=cwd,
            discovery_path=cwd / "asset-reload-agent.json",
            log_path=cwd / "asset-reload-agent.log",
        )
    except FeError as e:
        report.add(label, [str(e)])
        return
    try:
        client = mcpclient.connect(agent.discovery)
        before = _assets_report(client)
        if not before.get("hot_reload") or before.get("reloads") != 0:
            problems.append(f"unexpected initial state: {before}")

        problems += _material_edits(client, agent, material)

        client.call_ok("app_quit")
        result = agent.wait(30)
        if result.returncode != 0:
            problems.append(f"exit code {result.returncode} after asset hot reload")
        problems += runner.gpu_problems(result.output)
    except FeError as e:
        problems.append(str(e))
    finally:
        agent.kill()
    report.add(label, problems)


def _scene_run(report: Report, label: str, exe: Path, cwd: Path, scratch: Path) -> None:
    report.add(
        f"smoke: {label} renders a GPU-culled 3D scene (Instances1k, WARP)",
        _scene_run_problems(exe, cwd, scratch),
    )


def _scene_run_problems(exe: Path, cwd: Path, scratch: Path) -> list[str]:
    """`--map Maps/Instances1k` on WARP: the instance field is populated and drawn (sky plus
    many instance colors), with no GPU validation errors. Without shadows: on WARP the soft
    shadow filter (M6.6) made the run take over 3 minutes, and shadows have their own GPU tests
    and golden images."""
    shot = scratch / "packaged-scene.png"
    args = [
        "--frames",
        str(SMOKE_TICKS),
        *HEADLESS,
        *SHOT_SIZE,
        "--gpu",
        "warp",
        "--shadows",
        "off",
    ]
    result = runner.run_game(exe, [*args, "--map", "Maps/Instances1k", *_shot_args(shot)], cwd=cwd)
    problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=True)
    problems += runner.gpu_problems(result.output)
    if "scene populated instances=1000" not in result.output:
        problems.append("the map's instance field was not populated")
    if "scene rendering enabled" not in result.output:
        problems.append("scene rendering was not enabled")
    if 'scene path path="visibility"' not in result.output:
        problems.append("the scene was not drawn through the visibility buffer path")
    try:
        picture = pngdec.decode(shot.read_bytes())
        # Below the header: the sky and many differently colored instances.
        colors = {
            picture.pixel(x, y)[:3]
            for y in range(SHOT_HEIGHT // 3, SHOT_HEIGHT, 4)
            for x in range(0, SHOT_WIDTH, 4)
        }
        if len(colors) < 50:
            problems.append(f"the 3D scene looks empty ({len(colors)} distinct colors)")
    except (OSError, FeError) as e:
        problems.append(f"no scene screenshot: {e}")
    return problems


def _window_run_problems(output: str) -> list[str]:
    """A windowed run must create a window and present through the GPU without errors."""
    problems: list[str] = []
    if 'surface="window"' not in output:
        problems.append("no native window was created")
    problems += runner.gpu_problems(output)
    if 'presenter="d3d12-swapchain"' not in output:
        problems.append("frames were not presented through a D3D12 swapchain")
    if "gpu self-test passed" not in output:
        problems.append("the startup GPU self-test did not pass")
    return problems


def _smoke_editor_standalone(ctx: Context, report: Report) -> str | None:
    """Returns the 'map loaded' signature for the parity check."""
    spec = BuildSpec(Target.EDITOR, Config.DEVELOPMENT)
    exe = cargo.build(spec, ctx.project, ctx.target_root)
    with tempfile.TemporaryDirectory(prefix="fe-smoke-") as scratch:
        cwd = Path(scratch)
        shot = cwd / "editor-standalone.png"
        result = runner.run_game(
            exe, ["--frames", str(SMOKE_TICKS), *WINDOW, *SHOT_SIZE, *_shot_args(shot)], cwd=cwd
        )
        problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=True)
        problems += _screenshot_problems(shot)
        if 'mode="editor-standalone"' not in result.output:
            problems.append("run mode is not editor-standalone")
        if "cook-on-the-fly linked" not in result.output:
            problems.append("cooker not linked in the editor build")
        signature = runner.content_signature(result.output)
        if signature is None:
            problems.append("startup map not loaded (no 'map loaded' line)")
        problems += _shader_problems(result.output)
        problems += _window_run_problems(result.output)
        report.add(
            "smoke: editor-standalone opens a window, presents through the GPU swapchain, cooks "
            "on the fly and exits cleanly",
            problems,
        )

        result = runner.run_game(exe, ["--frames", "1", *WINDOW, "--gpu", "99"], cwd=cwd)
        report.add(
            "smoke: editor-standalone fails cleanly on a missing GPU adapter",
            runner.failure_problems(
                result, exit_code=runner.EXIT_ENVIRONMENT, needle="GPU adapter 99 does not exist"
            ),
        )

        missing = cwd / "NoSuchProject"
        result = runner.run_game(
            exe, ["--frames", "1", *HEADLESS, "--project", str(missing)], cwd=cwd
        )
        report.add(
            "smoke: editor-standalone fails cleanly on a missing project",
            runner.failure_problems(
                result, exit_code=runner.EXIT_DATA, needle="required directory missing"
            ),
        )
        _agent_session(
            report, "editor-standalone", exe=exe, cwd=cwd, scratch=cwd, mode="editor-standalone"
        )
        _shader_hot_reload(ctx, report, exe=exe, cwd=cwd)
        _asset_hot_reload(ctx, report, exe=exe, cwd=cwd)
        _crash_tests(
            report, "editor-standalone", exe=exe, cwd=cwd, scratch=cwd, mode="editor-standalone"
        )
    return signature


def package_build(
    ctx: Context, config: Config, *, profiling: bool = False, loose: bool = False
) -> tuple[Path, str]:
    """Build + incremental cook + stage (content in one `.fpak`, or loose cooked files with
    `loose`). Returns (staged dir, executable name)."""
    spec = BuildSpec(Target.STANDALONE, config, profiling)
    exe = cargo.build(spec, ctx.project, ctx.target_root)
    cooked = cook.cook(ctx.root, ctx.project, spec)

    def packer(content: Path, out: Path) -> None:
        print(cook.write_pak(ctx.root, content, out))

    staged = package.stage(
        ctx.project,
        spec,
        exe,
        cooked.out_dir,
        ctx.staged_root,
        None if loose else packer,
    )
    # DirectStorage next to the executable: packaged runs read through it (fallback: threads).
    dstorage.stage(ctx.root, staged)
    return staged, exe.name


def _packaged_boot_problems(
    result: runner.RunResult, *, expect_logs: bool
) -> tuple[list[str], str | None]:
    """Problems of a packaged boot run, and its 'map loaded' signature (when logs are
    expected)."""
    signature: str | None = None
    problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=expect_logs)
    if expect_logs:
        if 'mode="packaged"' not in result.output:
            problems.append("run mode is not packaged")
        signature = runner.content_signature(result.output)
        if signature is None:
            problems.append("startup map not loaded (no 'map loaded' line)")
        problems += _shader_problems(result.output)
        problems += _window_run_problems(result.output)
        if 'content="fpak"' not in result.output:
            problems.append("packaged content is not read from the .fpak container")
    if "cook-on-the-fly" in result.output:
        problems.append("packaged build reports the cooker")
    return problems, signature


def _smoke_packaged(ctx: Context, report: Report, config: Config) -> str | None:
    """Returns the 'map loaded' signature (test config) for the parity check."""
    staged, exe_name = package_build(ctx, config)
    label = f"packaged/{config.value}"
    signature: str | None = None
    with tempfile.TemporaryDirectory(prefix="fe-smoke-") as scratch:
        # Run from a copy outside the repo: packaged builds must not depend on the source tree.
        copy = runner.isolated_copy(staged, Path(scratch))
        copy_exe = copy / exe_name
        expect_logs = config is not Config.SHIPPING
        result = runner.run_game(copy_exe, ["--frames", str(SMOKE_TICKS), *WINDOW], cwd=copy)
        problems, signature = _packaged_boot_problems(result, expect_logs=expect_logs)
        report.add(f"smoke: {label} boots from an isolated copy and exits cleanly", problems)

        if config is Config.SHIPPING:
            shot = Path(scratch) / "shipping.png"
            result = runner.run_game(copy_exe, ["--frames", "1", *_shot_args(shot)], cwd=copy)
            problems = runner.failure_problems(
                result, exit_code=runner.EXIT_USAGE, needle="requires a build with automation"
            )
            if shot.exists():
                problems.append("shipping build wrote a screenshot")
            report.add(f"smoke: {label} has no automation (rejects --screenshot-on-exit)", problems)
            result = runner.run_game(copy_exe, ["--frames", "1", "--crash-test", "panic"], cwd=copy)
            report.add(
                f"smoke: {label} rejects --crash-test",
                runner.failure_problems(
                    result, exit_code=runner.EXIT_USAGE, needle="requires a dev or automation build"
                ),
            )
            return signature

        shot = Path(scratch) / "packaged-headless.png"
        result = runner.run_game(
            copy_exe,
            ["--frames", str(SMOKE_TICKS), *HEADLESS, *SHOT_SIZE, *_shot_args(shot)],
            cwd=copy,
        )
        problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=True)
        if 'surface="headless"' not in result.output:
            problems.append("headless run created a window")
        if "gpu disabled" not in result.output:
            problems.append("headless run created a GPU device without --gpu")
        if 'presenter="software"' not in result.output:
            problems.append("headless run without a GPU did not use the software presenter")
        problems += _screenshot_problems(shot)
        report.add(f"smoke: {label} runs headless and captures a frame", problems)

        _scene_run(report, label, copy_exe, copy, Path(scratch))

        _agent_session(
            report, label, exe=copy_exe, cwd=copy, scratch=Path(scratch), mode="packaged"
        )
        _agent_observe_tier(report, label, copy_exe, copy, Path(scratch))
        _crash_tests(report, label, exe=copy_exe, cwd=copy, scratch=Path(scratch), mode="packaged")

        result = runner.run_game(
            copy_exe, ["--frames", "1", *HEADLESS, "--project", scratch], cwd=copy
        )
        report.add(
            f"smoke: {label} rejects --project",
            runner.failure_problems(result, exit_code=runner.EXIT_DATA, needle="not allowed"),
        )

        for item in (copy / "Content").iterdir():
            item.unlink()
        result = runner.run_game(copy_exe, ["--frames", "1", *HEADLESS], cwd=copy)
        report.add(
            f"smoke: {label} fails cleanly when content is missing",
            runner.failure_problems(
                result, exit_code=runner.EXIT_DATA, needle="packaged content missing"
            ),
        )
    return signature


def golden_suite(
    ctx: Context, report: Report, *, update: bool = False, only: str | None = None
) -> Path | None:
    """Golden image tests (`<project>/Tests/golden/golden.toml`) on the packaged test build,
    plus editor-standalone parity of the HDR outputs. `FE_GPU` picks the adapter (default warp,
    whose references are deterministic and checked in). Returns the HTML report."""
    tests = [t for t in golden.load_specs(ctx.project.dir) if only in (None, t.name)]
    if not tests:
        report.add("golden: tests are defined", [f"no golden tests ({golden.SPEC_FILE})"])
        return None
    gpu = os.environ.get("FE_GPU", "warp")
    references = ctx.project.dir / golden.SPEC_FILE.parent
    staged, exe_name = package_build(ctx, Config.TEST)
    results: list[golden.TestResult] = []
    with tempfile.TemporaryDirectory(prefix="fe-golden-") as scratch_name:
        scratch = Path(scratch_name)
        copy = runner.isolated_copy(staged, scratch)
        for test in tests:
            result = golden.run_test(
                copy / exe_name, copy, test, references, scratch / test.name, gpu, update
            )
            results.append(result)
            verb = "recorded" if update else "matches its reference"
            report.add(f"golden: {test.name} ({result.vendor}) {verb}", result.problems)
        hdr_tests = [t for t in tests if any(o.kind == "hdr" for o in t.outputs)]
        if not update and hdr_tests:
            editor = cargo.build(
                BuildSpec(Target.EDITOR, Config.DEVELOPMENT), ctx.project, ctx.target_root
            )
            problems: list[str] = []
            for test in hdr_tests:
                out = scratch / f"editor-{test.name}"
                run = runner.run_game(
                    editor,
                    golden.game_args(test, out, gpu),
                    cwd=scratch,
                    timeout=1800 if test.single_core(gpu) else 600,
                    single_core=test.single_core(gpu),
                )
                problems += runner.clean_exit_problems(run, ticks=test.frames, expect_logs=True)
                if not problems:
                    problems += golden.compare_dirs(
                        out, scratch / test.name, test, test.parity_flip_mean
                    )
            report.add("golden: editor-standalone matches packaged (linear scene color)", problems)
        index = golden.write_report(ctx.root / "test-results" / "golden", results)
    print(f"golden report: {index}")
    return index


def cook_suite(ctx: Context, report: Report) -> None:
    """Incremental cooking end to end on the real project (D-022); the detailed cases are Rust
    unit tests in tools/cook."""
    spec = BuildSpec(Target.STANDALONE, Config.TEST)
    with tempfile.TemporaryDirectory(prefix="fe-cook-") as scratch:
        out = Path(scratch) / "out"
        first = cook.cook(ctx.root, ctx.project, spec, force=True, out_dir=out)
        report.add(
            "cook: forced cook cooks every asset",
            [] if first.counts[0] > 0 and first.counts[1] == 0 else [f"counts {first.counts}"],
        )
        shaders = [
            out / "Engine" / "Shaders" / "Fill.cshader",
            out / "Engine" / "Shaders" / "Overlay.cshader",
            out / "Engine" / "Shaders" / "Scene.cshader",
            out / "Engine" / "Fonts" / "Mono.cfont",
        ]
        report.add(
            "cook: engine shaders and fonts are cooked into the project's content",
            [f"missing {p}" for p in shaders if not p.is_file()],
        )
        second = cook.cook(ctx.root, ctx.project, spec, out_dir=out)
        report.add(
            "cook: re-cook without changes cooks nothing",
            [] if second.counts[0] == 0 else [f"recooked {second.cooked}"],
        )
        serial = cook.cook(
            ctx.root, ctx.project, spec, force=True, jobs=1, out_dir=Path(scratch) / "serial"
        )
        same = runner.tree_bytes(serial.out_dir) == runner.tree_bytes(out)
        report.add(
            "cook: serial and parallel cooks are byte-identical",
            [] if same else ["outputs differ"],
        )
