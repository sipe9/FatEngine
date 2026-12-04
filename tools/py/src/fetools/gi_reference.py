"""`fe gi-reference run`: the GI exit demos against the reference path tracer (M7.9).

For each demo in the project's `Tests/reference/reference.toml`, a packaged development build
renders the map twice on the machine's GPU, both from the same tick so the scene is the same:

- with probe GI (the map's own settings) after `frames` ticks, and
- with `--rt-debug reference`, the reference path tracer on the same scene (one sample per
  pixel a frame, accumulating while nothing changes), after `reference_frames` ticks.

An animated map is held at one moment with `hold_at` (`--hold-at`: the game presents that tick
from then on), so both renders see the same scene and the reference accumulates from the
moment's last change. `reference_hold_at` holds the reference alone (convergence after a
change: GI a little after it against the reference of a moment with the same light).

Each run writes a GPU capture; the two linear scene colours are compared by the mean of every
16 x 16 pixel block, per channel. Block means average the reference's noise away, and what GI
gets wrong (a leak, a missing bounce, colour that does not bleed) covers blocks rather than
pixels. The limits per demo: the mean ratio of the images, the median and the 90th percentile
of the blocks' relative error, over blocks with light (above 2 % of the 95th percentile).

Not part of `fe ci`: it needs a GPU with ray tracing and takes minutes per demo. Results go to
`test-results/gi-reference/` (the captures and `results.json`).
"""

from __future__ import annotations

import json
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Any, cast

import numpy as np
from numpy.typing import NDArray

from fetools import golden, runner
from fetools.errors import FeError

SPEC_FILE = Path("Tests") / "reference" / "reference.toml"
SIZE = (640, 360)
BLOCK = 16
# Blocks darker than this share of the 95th percentile block are left out (their relative error
# is noise). Not of the brightest: a light in view would leave out most of the room.
LIT_SHARE = 0.02

Image = NDArray[np.float32]


@dataclass(frozen=True)
class Demo:
    name: str
    map: str
    frames: int
    reference_frames: int
    mean_ratio: float
    median_block: float
    p90_block: float
    hold_at: int | None = None
    # The reference's hold when it differs from GI's.
    reference_hold_at: int | None = None


def load_specs(project_dir: Path) -> list[Demo]:
    """The project's demos (`Tests/reference/reference.toml`)."""
    path = project_dir / SPEC_FILE
    if not path.is_file():
        return []
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    demos: list[Demo] = []
    for raw in cast("list[dict[str, Any]]", data.get("demo", [])):
        try:
            demos.append(
                Demo(
                    name=str(raw["name"]),
                    map=str(raw["map"]),
                    frames=int(raw["frames"]),
                    reference_frames=int(raw["reference_frames"]),
                    mean_ratio=float(raw["mean_ratio"]),
                    median_block=float(raw["median_block"]),
                    p90_block=float(raw["p90_block"]),
                    hold_at=int(raw["hold_at"]) if "hold_at" in raw else None,
                    reference_hold_at=int(raw.get("reference_hold_at", raw.get("hold_at", -1)))
                    if "reference_hold_at" in raw or "hold_at" in raw
                    else None,
                )
            )
        except KeyError as e:
            raise FeError(f"{path}: a demo is missing {e}") from e
    return demos


@dataclass(frozen=True)
class Measure:
    """GI against the reference: the images' mean ratio, the blocks' relative errors."""

    mean_ratio: float
    median_block: float
    p90_block: float
    blocks: int


def block_means(image: Image, block: int = BLOCK) -> Image:
    """The mean of each `block` x `block` pixel block, per channel (partial blocks dropped)."""
    h, w = image.shape[0] // block * block, image.shape[1] // block * block
    cropped = image[:h, :w]
    return cropped.reshape(h // block, block, w // block, block, -1).mean(axis=(1, 3))


def measure(gi: Image, reference: Image) -> Measure:
    """GI's image against the reference's (linear RGB, the same size)."""
    if gi.shape != reference.shape:
        raise FeError(f"image sizes differ: {gi.shape} and {reference.shape}")
    g, r = block_means(gi), block_means(reference)
    lit = r > float(np.percentile(r, 95)) * LIT_SHARE
    if not lit.any():
        raise FeError("the reference is black")
    errors = np.abs(g[lit] - r[lit]) / r[lit]
    return Measure(
        mean_ratio=float(gi.mean() / max(float(reference.mean()), 1e-30)),
        median_block=float(np.median(errors)),
        p90_block=float(np.percentile(errors, 90)),
        blocks=int(lit.sum()),
    )


def problems(demo: Demo, m: Measure) -> list[str]:
    found: list[str] = []
    if abs(m.mean_ratio - 1.0) > demo.mean_ratio:
        found.append(f"mean ratio {m.mean_ratio:.3f} (limit 1 ± {demo.mean_ratio})")
    if m.median_block > demo.median_block:
        found.append(f"median block error {m.median_block:.3f} (limit {demo.median_block})")
    if m.p90_block > demo.p90_block:
        found.append(f"90th percentile block error {m.p90_block:.3f} (limit {demo.p90_block})")
    return found


def game_args(
    map_name: str, frames: int, out_dir: Path, reference: bool, hold_at: int | None = None
) -> list[str]:
    args = [
        "--map",
        map_name,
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
        "--gpu-capture-on-exit",
        str(out_dir),
    ]
    if reference:
        args += ["--rt-debug", "reference"]
    if hold_at is not None:
        args += ["--hold-at", str(hold_at)]
    return args


def capture(exe: Path, cwd: Path, args: list[str], frames: int, out_dir: Path) -> Image:
    result = runner.run_game(exe, args, cwd=cwd, timeout=3600)
    found = runner.clean_exit_problems(result, ticks=frames, expect_logs=True)
    found += runner.gpu_problems(result.output)
    image = out_dir / "scene_color.exr"
    if found or not image.is_file():
        raise FeError(f"{' '.join(args)}: {'; '.join(found) or 'no scene colour'}\n{result.output}")
    return golden.load_image(image)


def run(exe: Path, cwd: Path, project_dir: Path, out: Path, only: str | None) -> bool:
    """Runs the demos (or only `only`), prints each against its limits and writes
    `results.json` to `out`. Returns whether every demo is within its limits."""
    demos = [d for d in load_specs(project_dir) if only is None or d.name == only]
    if not demos:
        raise FeError(f"no demo {only!r} in {project_dir / SPEC_FILE}" if only else "no demos")
    results: list[dict[str, Any]] = []
    passed = True
    for demo in demos:
        gi_dir, ref_dir = out / demo.name / "gi", out / demo.name / "reference"
        for d in (gi_dir, ref_dir):
            d.mkdir(parents=True, exist_ok=True)
        gi = capture(
            exe,
            cwd,
            game_args(demo.map, demo.frames, gi_dir, False, demo.hold_at),
            demo.frames,
            gi_dir,
        )
        reference = capture(
            exe,
            cwd,
            game_args(demo.map, demo.reference_frames, ref_dir, True, demo.reference_hold_at),
            demo.reference_frames,
            ref_dir,
        )
        m = measure(gi, reference)
        found = problems(demo, m)
        passed = passed and not found
        print(
            f"{demo.name}: mean ratio {m.mean_ratio:.3f}, block error median {m.median_block:.3f}"
            f", 90th percentile {m.p90_block:.3f} ({m.blocks} blocks)"
            + ("" if not found else " -- " + "; ".join(found))
        )
        results.append({"demo": demo.name, "map": demo.map, **m.__dict__, "problems": found})
    (out / "results.json").write_text(
        json.dumps(results, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    return passed
