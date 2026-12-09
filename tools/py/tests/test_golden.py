"""The image compare harness (TESTING.md → Ground-truth validation: unit tests of the harness;
Python tooling: golden comparison with synthetic images of known differences)."""

import sys
from pathlib import Path

import numpy as np
import pytest

from fetools import golden, pngdec, proc
from fetools.errors import FeError

ROOT = Path(__file__).resolve().parents[3]


def _gradient(h: int = 48, w: int = 64) -> golden.Image:
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    return np.stack([x / w, y / h, (x + y) / (w + h)], axis=2).astype(np.float32)


def test_identical_images_have_zero_error() -> None:
    image = _gradient()
    for kind in ("ldr", "hdr"):
        _, mean = golden.flip(image, image, kind)
        assert mean == 0.0
    _, rel = golden.relmse(image, image)
    assert rel == 0.0


def test_relmse_matches_the_closed_form() -> None:
    ref = np.ones((8, 8, 3), np.float32)
    test = np.full((8, 8, 3), 1.1, np.float32)
    per_pixel, mean = golden.relmse(ref, test)
    expected = 0.1**2 / (1.0 + golden.RELMSE_EPSILON)
    assert mean == pytest.approx(expected, rel=1e-5)
    assert per_pixel.shape == (8, 8)


def test_noise_correction_removes_the_reference_variance() -> None:
    rng = np.random.default_rng(3)
    truth = np.full((256, 256, 3), 0.5, np.float32)
    variance = np.full_like(truth, 0.01)
    noisy_reference = truth + rng.normal(0.0, 0.1, truth.shape).astype(np.float32)
    _, raw = golden.relmse(noisy_reference, truth)
    _, corrected = golden.relmse(noisy_reference, truth, variance)
    assert raw > 0.02  # biased by the reference's noise
    assert abs(corrected) < raw * 0.1


def test_flip_grows_with_the_difference() -> None:
    image = _gradient()
    rng = np.random.default_rng(1)
    small = np.clip(image + rng.normal(0, 0.01, image.shape), 0, 1).astype(np.float32)
    large = np.clip(image + rng.normal(0, 0.2, image.shape), 0, 1).astype(np.float32)
    _, a = golden.flip(image, small, "ldr")
    _, b = golden.flip(image, large, "ldr")
    assert 0.0 < a < b
    _, c = golden.flip(image * 4, small * 4, "hdr")
    assert c > 0.0


def test_png_and_exr_writers_are_read_back_by_flip(tmp_path: Path) -> None:
    image = _gradient()
    png = tmp_path / "a.png"
    png.write_bytes(golden.encode_png(image))
    decoded = pngdec.decode(png.read_bytes())
    assert (decoded.width, decoded.height) == (64, 48)
    assert golden.load_image(png) == pytest.approx(np.round(image * 255) / 255, abs=1e-6)
    hdr = (image * 37.5).astype(np.float32)
    exr = tmp_path / "a.exr"
    exr.write_bytes(golden.encode_exr(hdr))
    assert np.array_equal(golden.load_image(exr), hdr), "FLOAT EXR round trip is exact"
    channels = golden.load_exr_channels(exr)
    assert sorted(channels) == ["B", "G", "R"]
    for i, name in enumerate("RGB"):
        assert np.array_equal(channels[name], hdr[..., i]), name
    png_as_exr = tmp_path / "b.exr"
    png_as_exr.write_bytes(png.read_bytes())
    with pytest.raises(FeError):
        golden.load_exr_channels(png_as_exr)


def test_compare_reports_threshold_violations(tmp_path: Path) -> None:
    image = (_gradient() * 2.0).astype(np.float32)
    (tmp_path / "ref.exr").write_bytes(golden.encode_exr(image))
    (tmp_path / "same.exr").write_bytes(golden.encode_exr(image))
    (tmp_path / "off.exr").write_bytes(golden.encode_exr((image * 1.3).astype(np.float32)))
    output = golden.Output("scene_color.exr", "hdr", flip_mean=0.01, relmse=1e-3)
    same = golden.compare(tmp_path / "ref.exr", tmp_path / "same.exr", output)
    assert not same.problems and same.relmse == 0.0
    off = golden.compare(tmp_path / "ref.exr", tmp_path / "off.exr", output)
    assert len(off.problems) == 2, off.problems
    assert set(off.images) == {"reference", "test", "flip", "relmse"}
    index = golden.write_report(
        tmp_path / "report",
        [
            golden.TestResult(
                golden.GoldenTest("t", "Maps/X", 1, (output,)), "warp", [off], off.problems
            )
        ],
    )
    text = index.read_text(encoding="utf-8")
    assert "FAIL" in text and "relMSE" in text
    assert len(list((tmp_path / "report").glob("*.png"))) == 4


def test_project_specs_parse_and_bad_kinds_are_rejected(tmp_path: Path) -> None:
    tests = golden.load_specs(ROOT / "projects" / "SampleGame")
    names = [t.name for t in tests]
    assert "boot" in names and "instances1k" in names
    assert any(o.kind == "hdr" and o.relmse is not None for t in tests for o in t.outputs)
    spec = tmp_path / golden.SPEC_FILE
    spec.parent.mkdir(parents=True)
    spec.write_text(
        '[[test]]\nname = "x"\nmap = "Maps/X"\n'
        'outputs = [{ file = "a.png", kind = "rgb", flip_mean = 0.1 }]\n',
        encoding="utf-8",
    )
    with pytest.raises(FeError):
        golden.load_specs(tmp_path)


def test_gi_goldens_run_on_one_core_on_warp_only() -> None:
    tests = {t.name: t for t in golden.load_specs(ROOT / "projects" / "SampleGame")}
    for name in ("gicornell", "giinterior", "gioutdoor"):
        assert tests[name].single_core("warp")
        assert not tests[name].single_core("auto")
    assert not tests["boot"].single_core("warp")


def test_parity_limits_default_and_can_be_loosened_per_test() -> None:
    tests = {t.name: t for t in golden.load_specs(ROOT / "projects" / "SampleGame")}
    assert tests["boot"].parity_flip_mean == golden.PARITY_FLIP_MEAN
    assert tests["materiallab"].parity_flip_mean > golden.PARITY_FLIP_MEAN


@pytest.mark.skipif(sys.platform != "win32", reason="process affinity is pinned on Windows only")
def test_single_core_capture_runs_the_child_on_one_core() -> None:
    script = (
        "import ctypes\n"
        "k = ctypes.windll.kernel32\n"
        "k.GetCurrentProcess.restype = ctypes.c_void_p\n"
        "m, s = ctypes.c_size_t(), ctypes.c_size_t()\n"
        "me = ctypes.c_void_p(k.GetCurrentProcess())\n"
        "k.GetProcessAffinityMask(me, ctypes.byref(m), ctypes.byref(s))\n"
        "print(bin(m.value).count('1'))\n"
    )
    pinned = proc.capture([sys.executable, "-I", "-c", script], timeout=60, single_core=True)
    assert pinned.returncode == 0, pinned.stderr
    assert pinned.stdout.strip() == "1"


def test_vendor_classes() -> None:
    def adapter(name: str) -> dict[str, object]:
        return {"frame": {"adapter": name}}

    assert golden.vendor_class(adapter("Microsoft Basic Render Driver")) == "warp"
    assert golden.vendor_class(adapter("NVIDIA GeForce RTX 5060 Ti")) == "nvidia"
    assert golden.vendor_class(adapter("AMD Radeon RX 9070")) == "amd"
    assert golden.vendor_class({}) == "other"
