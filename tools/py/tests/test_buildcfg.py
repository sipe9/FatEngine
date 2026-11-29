from pathlib import Path

import pytest

from fetools.buildcfg import BuildSpec, Config, Target
from fetools.errors import FeError
from fetools.paths import exe_name


def test_editor_builds_only_in_dev_configs() -> None:
    BuildSpec(Target.EDITOR, Config.DEBUG)
    BuildSpec(Target.EDITOR, Config.DEVELOPMENT)
    for config in (Config.TEST, Config.SHIPPING):
        with pytest.raises(FeError):
            BuildSpec(Target.EDITOR, config)


def test_features_are_explicit_and_editor_only_in_editor() -> None:
    editor = BuildSpec(Target.EDITOR, Config.DEVELOPMENT)
    assert editor.feature_args() == [
        "--no-default-features",
        "--features",
        "editor,dev_tools,automation",
    ]
    for config in Config:
        spec = BuildSpec(Target.STANDALONE, config)
        assert spec.feature_args()[0] == "--no-default-features"
        assert "editor" not in spec.features


def test_shipping_has_no_automation_or_dev_tools() -> None:
    spec = BuildSpec(Target.STANDALONE, Config.SHIPPING)
    assert spec.features == ()
    assert spec.feature_args() == ["--no-default-features"]


def test_test_config_keeps_automation_only() -> None:
    assert BuildSpec(Target.STANDALONE, Config.TEST).features == ("automation",)


def test_profiles_and_exe_paths() -> None:
    root = Path("T")
    debug = BuildSpec(Target.EDITOR, Config.DEBUG)
    assert debug.profile == "dev"
    assert debug.exe_path(root, "Game") == root / "editor" / "debug" / exe_name("Game")
    test = BuildSpec(Target.STANDALONE, Config.TEST)
    assert test.profile == "test-pkg"
    assert test.exe_path(root, "Game") == root / "standalone" / "test-pkg" / exe_name("Game")


def test_profiling_adds_the_feature_and_its_own_target_dir() -> None:
    root = Path("T")
    plain = BuildSpec(Target.STANDALONE, Config.TEST)
    profiled = BuildSpec(Target.STANDALONE, Config.TEST, profiling=True)
    assert profiled.features == ("automation", "profiling")
    assert "profiling" not in plain.features
    assert profiled.target_dir(root) != plain.target_dir(root)
    shipping = BuildSpec(Target.STANDALONE, Config.SHIPPING, profiling=True)
    assert shipping.feature_args() == ["--no-default-features", "--features", "profiling"]


def test_editor_and_standalone_never_share_a_target_dir() -> None:
    root = Path("T")
    editor = BuildSpec(Target.EDITOR, Config.DEVELOPMENT).target_dir(root)
    standalone = BuildSpec(Target.STANDALONE, Config.DEVELOPMENT).target_dir(root)
    assert editor != standalone
