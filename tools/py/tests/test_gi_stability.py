"""`fe gi-stability`: camera path keys, the windows and the specs (GI v2 step 0)."""

import math
from pathlib import Path

import pytest

from fetools import gi_reference, gi_stability
from fetools.errors import FeError

ROOT = Path(__file__).resolve().parents[3]


def _path(*segments: gi_stability.Segment, yaw: float = 0.0) -> gi_stability.CameraPath:
    return gi_stability.CameraPath("p", (0.0, 1.0, 0.0), yaw, 0.0, segments)


def test_keys_start_at_the_start_pose_and_run_one_a_tick() -> None:
    keys = gi_stability.camera_keys(_path(gi_stability.Segment(1.0, forward=6.0)), 100)
    assert len(keys) == 61
    assert keys[0] == {"tick": 100, "position": [0.0, 1.0, 0.0], "yaw": 0.0, "pitch": 0.0}
    # Yaw 0 looks along -Z: six metres north in a second.
    assert keys[-1]["tick"] == 160
    assert keys[-1]["position"] == pytest.approx([0.0, 1.0, -6.0])


def test_right_is_the_cameras_right_and_turns_follow_yaw() -> None:
    keys = gi_stability.camera_keys(_path(gi_stability.Segment(0.5, right=8.0), yaw=90.0), 0)
    # Looking along +X, right is +Z.
    assert keys[-1]["position"] == pytest.approx([0.0, 1.0, 4.0])
    turn = gi_stability.camera_keys(
        _path(gi_stability.Segment(0.1, yaw=900.0), gi_stability.Segment(0.4)), 0
    )
    assert len(turn) == 31
    assert turn[6]["yaw"] == pytest.approx(90.0)
    assert turn[-1]["yaw"] == pytest.approx(90.0)
    assert (
        gi_stability.motion_ticks(_path(gi_stability.Segment(0.1), gi_stability.Segment(0.4))) == 30
    )


def test_windows_cover_their_ticks_only() -> None:
    frames = [{"tick": t, "change": float(t)} for t in range(10)]
    w = gi_stability.window(frames, 2, 5)
    assert (w.mean, w.worst, w.frames) == (3.5, 5.0, 4)
    assert w.p95 == 5.0
    empty = gi_stability.window(frames, 20, 30)
    assert empty.frames == 0
    assert math.isnan(empty.mean)


def test_gi_off_keeps_the_rest_of_the_lighting() -> None:
    demo = gi_stability.Demo("d", "Maps/M", settle=10, hold_at=5)
    on = gi_stability.game_args(demo, 99, Path("p.json"), Path("r.json"), gi=True)
    off = gi_stability.game_args(demo, 99, Path("p.json"), Path("r.json"), gi=False)
    assert "--gi" not in on
    assert on[on.index("--hold-at") + 1] == "5"
    # GI on is the default mode's flags (the screen probes) after the common ones.
    mode = gi_reference.GI_MODES["screen"]
    assert on[-len(mode) :] == mode
    assert off[len(on) - len(mode) :] == gi_stability.GI_OFF
    no_hold = gi_stability.Demo("d", "Maps/M", settle=10)
    assert "--hold-at" not in gi_stability.game_args(no_hold, 9, Path("p"), Path("r"), gi=True)


def test_the_sample_games_paths_load() -> None:
    demos = gi_stability.load_specs(ROOT / "projects" / "SampleGame")
    names = {d.name: d for d in demos}
    assert set(names) == {"gioutdoor", "giinterior", "gicornell"}
    outdoor = {p.name: p for p in names["gioutdoor"].paths}
    assert set(outdoor) == {"walk", "strafe", "flight", "turn", "quick-turn", "flicks"}
    assert outdoor["flight"].segments[0].forward == 20.0
    assert all(p.ratio_limit == 1.25 for d in demos for p in d.paths)
    assert names["gicornell"].hold_at is None


def test_unknown_segment_keys_are_refused(tmp_path: Path) -> None:
    spec = tmp_path / gi_stability.SPEC_FILE
    spec.parent.mkdir(parents=True)
    spec.write_text(
        '[[demo]]\nname = "d"\nmap = "M"\n[[demo.path]]\nname = "p"\nposition = [0, 0, 0]\n'
        "segments = [{ seconds = 1.0, sideways = 2.0 }]\n",
        encoding="utf-8",
    )
    with pytest.raises(FeError, match="sideways"):
        gi_stability.load_specs(tmp_path)
