from fetools import gpu, runner


def test_summary_of_a_baseline_device() -> None:
    ok, line = gpu.summary(
        {
            "device": {
                "adapter": {"name": "GPU X", "driver_version": "1.2.3.4"},
                "capabilities": {
                    "feature_level": "12.2",
                    "shader_model": "6.8",
                    "raytracing_tier": "1.1",
                },
                "meets_baseline": True,
            }
        }
    )
    assert ok
    assert line == "GPU X (driver 1.2.3.4): FL 12.2, SM 6.8, DXR 1.1"


def test_summary_of_a_failed_selection() -> None:
    ok, line = gpu.summary({"device": {"error": "no GPU meets the minimum requirements\n  ..."}})
    assert not ok
    assert line == "no GPU meets the minimum requirements"


def test_warp_device_is_not_a_baseline_pass() -> None:
    ok, _ = gpu.summary({"device": {"adapter": {"name": "WARP"}, "meets_baseline": False}})
    assert not ok


def test_gpu_problems() -> None:
    good = "gpu ready adapter=X\n...\ngpu shutdown validation_errors=0 validation_warnings=2\n"
    assert runner.gpu_problems(good) == []
    assert runner.gpu_problems("gpu ready\ngpu shutdown validation_errors=3") == [
        "3 GPU validation errors"
    ]
    assert len(runner.gpu_problems("")) == 2
