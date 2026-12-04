"""`fe gi-reference`: the block comparison and the demo specs, on synthetic images (M7.9)."""

from pathlib import Path

import numpy as np
import pytest

from fetools import gi_reference
from fetools.errors import FeError

ROOT = Path(__file__).resolve().parents[3]


def _image(h: int = 64, w: int = 96) -> gi_reference.Image:
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    return np.stack([x / w + 0.1, y / h + 0.1, np.full_like(x, 0.5)], axis=2).astype(np.float32)


def test_block_means_average_each_block_and_drop_partial_ones() -> None:
    image = np.zeros((40, 33, 3), np.float32)
    image[:16, :16] = 2.0
    means = gi_reference.block_means(image)
    assert means.shape == (2, 2, 3)
    assert means[0, 0, 0] == pytest.approx(2.0)
    assert means[1, 1, 0] == 0.0


def test_the_same_image_measures_no_error() -> None:
    m = gi_reference.measure(_image(), _image())
    assert m.mean_ratio == pytest.approx(1.0)
    assert m.median_block == 0.0
    assert m.p90_block == 0.0
    assert m.blocks == 4 * 6 * 3


def test_pixel_noise_averages_away_but_a_dark_corner_does_not() -> None:
    reference = _image()
    rng = np.random.default_rng(7)
    noisy = reference * rng.uniform(0.5, 1.5, reference.shape).astype(np.float32)
    assert gi_reference.measure(noisy, reference).p90_block < 0.1
    leak = reference.copy()
    leak[:32, :48] *= 0.5
    m = gi_reference.measure(leak, reference)
    assert m.p90_block == pytest.approx(0.5, abs=1e-5)
    assert m.mean_ratio < 0.95


def test_limits_name_what_is_out() -> None:
    demo = gi_reference.Demo("d", "Maps/D", 1, 1, mean_ratio=0.1, median_block=0.1, p90_block=0.2)
    within = gi_reference.Measure(1.05, 0.05, 0.15, 10)
    assert gi_reference.problems(demo, within) == []
    out = gi_reference.Measure(0.8, 0.2, 0.3, 10)
    assert len(gi_reference.problems(demo, out)) == 3


def test_a_black_reference_or_other_size_is_refused() -> None:
    with pytest.raises(FeError):
        gi_reference.measure(_image(), np.zeros_like(_image()))
    with pytest.raises(FeError):
        gi_reference.measure(_image(32), _image())


def test_the_sample_project_lists_its_demos() -> None:
    demos = gi_reference.load_specs(ROOT / "projects" / "SampleGame")
    assert "gicornell" in [d.name for d in demos]
    for d in demos:
        assert d.reference_frames > d.frames > 0
        assert (ROOT / "projects" / "SampleGame" / "Content" / f"{d.map}.fmap").is_file()
