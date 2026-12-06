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


def test_the_surface_mask_comes_from_the_half_resolution_depth() -> None:
    depth = np.zeros((4, 6), np.float32)
    depth[2:, :] = 0.01
    mask = gi_reference.surface_mask(depth, (8, 11))
    assert mask.shape == (8, 11)
    assert not mask[:4].any()
    assert mask[4:].all()
    with pytest.raises(FeError):
        gi_reference.surface_mask(depth, (9, 12))


def test_shade_is_the_dim_surface_blocks_and_leaves_the_sky_out() -> None:
    # 2 x 4 blocks: a bright sunlit block, dim shaded blocks, and a top row of sky.
    reference = np.full((32, 64, 3), 0.1, np.float32)
    reference[16:, :16] = 4.0
    surface = np.zeros((32, 64), bool)
    surface[16:] = True
    gi = reference.copy()
    gi[:16] = 9.0  # the sky is off, but it is not measured
    shade = gi_reference.measure_shade(gi, reference, surface)
    assert shade is not None
    assert shade.blocks == 3
    assert shade.median_block == pytest.approx(0.0)
    # A leak lights one shaded block.
    gi[16:, 48:] *= 1.5
    shade = gi_reference.measure_shade(gi, reference, surface)
    assert shade is not None
    assert shade.p90_block == pytest.approx(0.5, abs=0.11)
    assert shade.ratio == pytest.approx(1.5 / 3 + 2 / 3)
    assert gi_reference.measure_shade(gi, reference, np.zeros_like(surface)) is None


def test_shade_limits_apply_only_where_set() -> None:
    m = gi_reference.Measure(1.0, 0.0, 0.0, 10)
    leaky = gi_reference.Shade(1.2, 0.1, 0.3, 5)
    plain = gi_reference.Demo("d", "M", 1, 1, mean_ratio=0.1, median_block=0.1, p90_block=0.2)
    assert gi_reference.problems(plain, m, leaky) == []
    strict = gi_reference.Demo(
        "d",
        "M",
        1,
        1,
        mean_ratio=0.1,
        median_block=0.1,
        p90_block=0.2,
        shade_median_block=0.05,
        shade_p90_block=0.12,
    )
    assert len(gi_reference.problems(strict, m, leaky)) == 2
    assert gi_reference.problems(strict, m, None) == ["no surface blocks in shade"]
    sunset = [
        d
        for d in gi_reference.load_specs(ROOT / "projects" / "SampleGame")
        if d.name == "gioutdoor-sunset"
    ]
    assert sunset[0].shade_p90_block == 0.12
