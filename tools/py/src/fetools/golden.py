"""Golden image tests and the image compare harness (TESTING.md → Golden images; D-024).

A golden test runs the packaged game headless on a map for N frames with
`--gpu-capture-on-exit`, then compares outputs of that native capture with references stored
per vendor class in `<project>/Tests/golden/<test>/<vendor>/`:
- `ldr` outputs (the presented frame, sRGB PNG): LDR-FLIP mean;
- `hdr` outputs (the linear scene color before tonemapping, EXR): HDR-FLIP mean and relMSE.

FLIP is NVIDIA's reference implementation (`flip-evaluator`, BSD-3). relMSE is
`mean(((t - r)^2 - var) / (r^2 + eps))`: with the reference's per-pixel variance (path-traced
references, later), the noise term is removed. Every run writes an HTML report with the images
and error maps to `test-results/golden/`. `fe golden update` replaces references (review them).
"""

from __future__ import annotations

import html
import json
import shutil
import struct
import tempfile
import tomllib
import zlib
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, cast

import flip_evaluator  # pyright: ignore[reportMissingTypeStubs]
import numpy as np
from numpy.typing import NDArray

from fetools import runner
from fetools.errors import FeError

Image = NDArray[np.float32]

SPEC_FILE = Path("Tests") / "golden" / "golden.toml"
SIZE = (640, 360)
RELMSE_EPSILON = 0.01


# The default FLIP limit of editor-standalone/packaged parity of HDR outputs.
PARITY_FLIP_MEAN = 0.001


@dataclass(frozen=True)
class Output:
    """One compared file of a test, with its thresholds."""

    file: str
    kind: str  # "ldr" | "hdr"
    flip_mean: float
    relmse: float | None = None


@dataclass(frozen=True)
class GoldenTest:
    name: str
    map: str
    frames: int
    outputs: tuple[Output, ...]
    # On WARP, run the game on one CPU core (`runner.run_game`): GI's renders are otherwise in one
    # of two modes from run to run. About 5x slower, so only where it is needed.
    warp_single_core: bool = False
    # The FLIP limit of editor-standalone/packaged parity (`compare_dirs`) for this test's HDR
    # outputs.
    parity_flip_mean: float = PARITY_FLIP_MEAN

    def single_core(self, gpu: str) -> bool:
        """Whether this test's runs on `gpu` are pinned to one core."""
        return self.warp_single_core and gpu == "warp"


def load_specs(project_dir: Path) -> list[GoldenTest]:
    """The project's golden tests (`Tests/golden/golden.toml`)."""
    path = project_dir / SPEC_FILE
    if not path.is_file():
        return []
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    tests: list[GoldenTest] = []
    for raw in cast("list[dict[str, Any]]", data.get("test", [])):
        outputs: list[Output] = []
        for o in cast("list[dict[str, Any]]", raw.get("outputs", [])):
            kind = str(o["kind"])
            if kind not in ("ldr", "hdr"):
                raise FeError(f"{path}: output kind must be ldr or hdr, not {kind!r}")
            relmse = o.get("relmse")
            outputs.append(
                Output(
                    file=str(o["file"]),
                    kind=kind,
                    flip_mean=float(o["flip_mean"]),
                    relmse=None if relmse is None else float(relmse),
                )
            )
        tests.append(
            GoldenTest(
                name=str(raw["name"]),
                map=str(raw["map"]),
                frames=int(raw.get("frames", 30)),
                outputs=tuple(outputs),
                warp_single_core=bool(raw.get("warp_single_core", False)),
                parity_flip_mean=float(raw.get("parity_flip_mean", PARITY_FLIP_MEAN)),
            )
        )
    return tests


def load_image(path: Path) -> Image:
    """RGB float image (HxWx3): PNG in [0, 1] (sRGB-encoded), EXR linear."""
    loaded = cast("Any", flip_evaluator).load(str(path))
    image = np.asarray(loaded, dtype=np.float32)
    if image.ndim == 2:
        image = image[:, :, None]
    if image.shape[2] == 1:
        image = np.repeat(image, 3, axis=2)
    return np.ascontiguousarray(image[:, :, :3])


def load_exr_channels(path: Path) -> dict[str, NDArray[np.float32]]:
    """Every channel (HxW) of an EXR in the engine's form (`fe_platform::exr`: single-part
    scanline, uncompressed, HALF or FLOAT), by name. FLIP's loader gives only RGB."""
    data = path.read_bytes()
    if data[:4] != b"\x76\x2f\x31\x01":
        raise FeError(f"{path}: not an EXR")
    at = 8
    channels: list[tuple[str, int]] = []
    window: tuple[int, int, int, int] | None = None
    compression = 0
    while data[at] != 0:
        name_end = data.index(0, at)
        type_end = data.index(0, name_end + 1)
        name = data[at:name_end].decode()
        size = int.from_bytes(data[type_end + 1 : type_end + 5], "little")
        value = data[type_end + 5 : type_end + 5 + size]
        if name == "channels":
            i = 0
            while value[i] != 0:
                end = value.index(0, i)
                kind = int.from_bytes(value[end + 1 : end + 5], "little")
                channels.append((value[i:end].decode(), kind))
                i = end + 17
        elif name == "dataWindow":
            window = cast(
                "tuple[int, int, int, int]",
                tuple(
                    int.from_bytes(value[j : j + 4], "little", signed=True) for j in range(0, 16, 4)
                ),
            )
        elif name == "compression":
            compression = value[0]
        at = type_end + 5 + size
    if window is None or compression != 0 or any(kind not in (1, 2) for _, kind in channels):
        raise FeError(f"{path}: not an uncompressed scanline EXR of HALF or FLOAT channels")
    width, height = window[2] - window[0] + 1, window[3] - window[1] + 1
    at += 1 + height * 8
    dtypes = [np.dtype("<f2") if kind == 1 else np.dtype("<f4") for _, kind in channels]
    line = sum(d.itemsize for d in dtypes) * width
    out = {name: np.zeros((height, width), np.float32) for name, _ in channels}
    for y in range(height):
        block = at + y * (8 + line) + 8
        for (name, _), dtype in zip(channels, dtypes, strict=True):
            out[name][y] = np.frombuffer(data, dtype, width, block)
            block += dtype.itemsize * width
    return out


def flip(reference: Image, test: Image, kind: str) -> tuple[Image, float]:
    """FLIP error map (HxW, 0 = identical, 1 = maximal) and its mean."""
    dynamic = "HDR" if kind == "hdr" else "LDR"
    error_map, mean, _ = cast("Any", flip_evaluator).evaluate(
        np.ascontiguousarray(reference, dtype=np.float32),
        np.ascontiguousarray(test, dtype=np.float32),
        dynamic,
        applyMagma=False,
    )
    errors = np.asarray(error_map, dtype=np.float32)
    return errors.reshape(errors.shape[0], errors.shape[1]), float(mean)


def relmse(
    reference: Image, test: Image, variance: Image | None = None, epsilon: float = RELMSE_EPSILON
) -> tuple[Image, float]:
    """Relative MSE per pixel (mean over channels) and overall. With `variance` (of the
    reference's per-pixel estimate), the metric is noise-corrected: the variance's expected
    contribution is subtracted from the squared error, and the denominator uses a 3x3
    box-filtered reference so its own noise does not correlate with the numerator."""
    ref = reference.astype(np.float64)
    squared = (test.astype(np.float64) - ref) ** 2
    denominator = ref
    if variance is not None:
        squared = squared - variance.astype(np.float64)
        padded = np.pad(ref, ((1, 1), (1, 1), (0, 0)), mode="edge")
        h, w = ref.shape[:2]
        denominator = (
            sum(padded[dy : dy + h, dx : dx + w] for dy in range(3) for dx in range(3)) / 9.0
        )
    per = squared / (denominator**2 + epsilon)
    per_pixel = per.mean(axis=2)
    return per_pixel.astype(np.float32), float(per.mean())


@dataclass
class Comparison:
    output: Output
    flip_mean: float = 0.0
    relmse: float | None = None
    max_abs: float = 0.0
    problems: list[str] = field(default_factory=list[str])
    images: dict[str, Image] = field(default_factory=dict[str, Image])


def display(image: Image, kind: str) -> Image:
    """What the report shows: LDR as is; HDR linear → clamp → sRGB."""
    if kind == "ldr":
        return np.clip(image, 0.0, 1.0)
    c = np.clip(image, 0.0, 1.0)
    return np.where(c <= 0.0031308, c * 12.92, 1.055 * np.power(c, 1.0 / 2.4) - 0.055).astype(
        np.float32
    )


def heat(values: Image, scale: float) -> Image:
    """A black → red → yellow → white heat map of `values / scale` (clamped)."""
    t = np.clip(values / max(scale, 1e-12), 0.0, 1.0)
    rgb = np.stack([np.clip(t * 3, 0, 1), np.clip(t * 3 - 1, 0, 1), np.clip(t * 3 - 2, 0, 1)], 2)
    return rgb.astype(np.float32)


def compare(reference: Path, test: Path, output: Output) -> Comparison:
    result = Comparison(output)
    ref, img = load_image(reference), load_image(test)
    if ref.shape != img.shape:
        result.problems.append(
            f"{output.file}: size {img.shape[1::-1]} != reference {ref.shape[1::-1]}"
        )
        return result
    flip_map, result.flip_mean = flip(ref, img, output.kind)
    result.max_abs = float(np.abs(img - ref).max())
    result.images = {
        "reference": display(ref, output.kind),
        "test": display(img, output.kind),
        "flip": heat(flip_map, 1.0),
    }
    if result.flip_mean > output.flip_mean:
        result.problems.append(
            f"{output.file}: FLIP {result.flip_mean:.5f} > {output.flip_mean:.5f}"
        )
    if output.kind == "hdr":
        rel_map, result.relmse = relmse(ref, img)
        result.images["relmse"] = heat(rel_map, max(output.relmse or 0.0, 1e-6) * 10)
        if output.relmse is not None and result.relmse > output.relmse:
            result.problems.append(
                f"{output.file}: relMSE {result.relmse:.3g} > {output.relmse:.3g}"
            )
    return result


def encode_png(rgb: Image) -> bytes:
    """8-bit RGB PNG of an HxWx3 image in [0, 1]."""
    data = np.round(np.clip(rgb, 0.0, 1.0) * 255.0).astype(np.uint8)
    height, width = data.shape[:2]
    raw = b"".join(b"\x00" + data[y].tobytes() for y in range(height))

    def chunk(kind: bytes, body: bytes) -> bytes:
        crc = zlib.crc32(kind + body) & 0xFFFFFFFF
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", crc)

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(raw, 6))
        + chunk(b"IEND", b"")
    )


def encode_exr(rgb: Image) -> bytes:
    """Uncompressed scanline FLOAT EXR of an HxWx3 linear image (test fixtures, references
    produced outside the engine)."""
    height, width = rgb.shape[:2]

    def attribute(name: str, kind: str, value: bytes) -> bytes:
        return name.encode() + b"\0" + kind.encode() + b"\0" + struct.pack("<I", len(value)) + value

    chlist = b"".join(c + b"\0" + struct.pack("<iiii", 2, 0, 1, 1) for c in (b"B", b"G", b"R"))
    window = struct.pack("<iiii", 0, 0, width - 1, height - 1)
    header = (
        b"\x76\x2f\x31\x01"
        + struct.pack("<I", 2)
        + attribute("channels", "chlist", chlist + b"\0")
        + attribute("compression", "compression", b"\0")
        + attribute("dataWindow", "box2i", window)
        + attribute("displayWindow", "box2i", window)
        + attribute("lineOrder", "lineOrder", b"\0")
        + attribute("pixelAspectRatio", "float", struct.pack("<f", 1.0))
        + attribute("screenWindowCenter", "v2f", struct.pack("<ff", 0.0, 0.0))
        + attribute("screenWindowWidth", "float", struct.pack("<f", 1.0))
        + b"\0"
    )
    line = width * 3 * 4
    first = len(header) + height * 8
    offsets = b"".join(struct.pack("<Q", first + y * (8 + line)) for y in range(height))
    planes = np.ascontiguousarray(rgb.astype("<f4"))
    blocks = b"".join(
        struct.pack("<ii", y, line)
        + planes[y, :, 2].tobytes()
        + planes[y, :, 1].tobytes()
        + planes[y, :, 0].tobytes()
        for y in range(height)
    )
    return header + offsets + blocks


def vendor_class(manifest: dict[str, Any]) -> str:
    """References are kept per vendor class: warp, nvidia, amd, intel or other."""
    adapter = str(cast("dict[str, Any]", manifest.get("frame", {})).get("adapter", "")).lower()
    for needle, vendor in (
        ("basic render", "warp"),
        ("nvidia", "nvidia"),
        ("amd", "amd"),
        ("radeon", "amd"),
        ("intel", "intel"),
    ):
        if needle in adapter:
            return vendor
    return "other"


@dataclass
class TestResult:
    test: GoldenTest
    vendor: str
    comparisons: list[Comparison] = field(default_factory=list[Comparison])
    problems: list[str] = field(default_factory=list[str])
    updated: list[str] = field(default_factory=list[str])


def game_args(test: GoldenTest, out_dir: Path, gpu: str) -> list[str]:
    return [
        "--map",
        test.map,
        "--frames",
        str(test.frames),
        "--headless",
        "--width",
        str(SIZE[0]),
        "--height",
        str(SIZE[1]),
        "--gpu",
        gpu,
        "--gpu-capture-on-exit",
        str(out_dir),
    ]


def run_test(  # noqa: PLR0917 - one call site; the arguments read best positionally
    exe: Path, cwd: Path, test: GoldenTest, references: Path, out_dir: Path, gpu: str, update: bool
) -> TestResult:
    """Runs one golden test and compares (or, with `update`, stores) its outputs."""
    result = runner.run_game(
        exe,
        game_args(test, out_dir, gpu),
        cwd=cwd,
        timeout=1800 if test.single_core(gpu) else 600,
        single_core=test.single_core(gpu),
    )
    problems = runner.clean_exit_problems(result, ticks=test.frames, expect_logs=True)
    problems += runner.gpu_problems(result.output)
    manifest_path = out_dir / "manifest.json"
    manifest: dict[str, Any] = (
        json.loads(manifest_path.read_text(encoding="utf-8")) if manifest_path.is_file() else {}
    )
    outcome = TestResult(test, vendor_class(manifest), problems=problems)
    if problems:
        return outcome
    ref_dir = references / test.name / outcome.vendor
    for output in test.outputs:
        produced = out_dir / output.file
        if not produced.is_file():
            outcome.problems.append(f"{output.file} was not produced")
            continue
        reference = ref_dir / output.file
        if update:
            ref_dir.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(produced, reference)
            outcome.updated.append(str(reference))
            continue
        if not reference.is_file():
            outcome.problems.append(
                f"reference missing: {reference} (record it with `fe golden update`)"
            )
            continue
        comparison = compare(reference, produced, output)
        outcome.comparisons.append(comparison)
        outcome.problems += comparison.problems
    return outcome


def compare_dirs(a: Path, b: Path, test: GoldenTest, max_flip: float) -> list[str]:
    """Parity between two runs of one test (e.g. editor-standalone vs packaged): every HDR
    output must agree within `max_flip`."""
    problems: list[str] = []
    for output in test.outputs:
        if output.kind != "hdr":
            continue
        strict = Output(output.file, output.kind, max_flip, None)
        problems += [
            f"{test.name}: {p}" for p in compare(a / output.file, b / output.file, strict).problems
        ]
    return problems


def write_report(directory: Path, results: list[TestResult]) -> Path:
    """An HTML page with every compared output: reference, test and error maps."""
    if directory.exists():
        shutil.rmtree(directory)
    directory.mkdir(parents=True)
    rows: list[str] = []
    for result in results:
        status = "fail" if result.problems else "pass"
        rows.append(
            f'<h2 class="{status}">{html.escape(result.test.name)} '
            f"<small>{html.escape(result.test.map)} · {result.test.frames} frames · "
            f"{result.vendor} · {status.upper()}</small></h2>"
        )
        rows.extend(f'<p class="problem">{html.escape(p)}</p>' for p in result.problems)
        for c in result.comparisons:
            o = c.output
            metrics = f"FLIP {c.flip_mean:.5f} (≤ {o.flip_mean})"
            if c.relmse is not None:
                metrics += f" · relMSE {c.relmse:.3g} (≤ {o.relmse})"
            metrics += f" · max |Δ| {c.max_abs:.4f}"
            cells: list[str] = []
            for label, image in c.images.items():
                name = f"{result.test.name}-{Path(o.file).stem}-{label}.png"
                (directory / name).write_bytes(encode_png(image))
                cells.append(f'<figure><img src="{name}"><figcaption>{label}</figcaption></figure>')
            rows.append(
                f"<h3>{html.escape(o.file)} <small>{o.kind.upper()} · {metrics}</small></h3>"
                f'<div class="row">{"".join(cells)}</div>'
            )
    page = f"""<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>FatEngine golden report</title>
<style>
body {{ font: 15px Bahnschrift, Arial, sans-serif; margin: 24px; background: #15181c;
       color: #e8eaed; }}
small, figcaption {{ font-family: Consolas, monospace; font-size: 13px; }}
h2 {{ margin-top: 32px; }} h2.pass {{ color: #6fcf8f; }} h2.fail {{ color: #ff7a6b; }}
small {{ color: #b4bac1; font-weight: normal; }}
.problem {{ color: #ff7a6b; }}
.row {{ display: flex; gap: 12px; flex-wrap: wrap; }}
figure {{ margin: 0; }}
img {{ width: 320px; image-rendering: pixelated; border: 1px solid #30363d; }}
figcaption {{ color: #b4bac1; }}
</style></head><body>
<h1>Golden report</h1>
<p>{sum(not r.problems for r in results)} of {len(results)} tests pass.
FLIP maps: black = identical, white = maximal error. relMSE maps are scaled to 10 times the
threshold.</p>
{"".join(rows)}
</body></html>
"""
    index = directory / "index.html"
    index.write_text(page, encoding="utf-8", newline="\n")
    return index


def scratch_dir(prefix: str) -> tempfile.TemporaryDirectory[str]:
    return tempfile.TemporaryDirectory(prefix=prefix)
