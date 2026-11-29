"""Build targets and configurations (docs/features/build-targets.md)."""

from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path

from fetools.errors import FeError
from fetools.paths import exe_name


class Target(StrEnum):
    EDITOR = "editor"
    """Editor build of the game (editor-standalone run mode)."""
    STANDALONE = "standalone"
    """Packaged build: runtime + game code only."""


class Config(StrEnum):
    DEBUG = "debug"
    DEVELOPMENT = "development"
    TEST = "test"
    SHIPPING = "shipping"


CARGO_PROFILE: dict[Config, str] = {
    Config.DEBUG: "dev",
    Config.DEVELOPMENT: "release",
    Config.TEST: "test-pkg",
    Config.SHIPPING: "shipping",
}

# Cargo puts the `dev` profile into `debug/`; other profiles use their own name.
_PROFILE_DIR: dict[str, str] = {"dev": "debug"}

EDITOR_CONFIGS = (Config.DEBUG, Config.DEVELOPMENT)

_STANDALONE_FEATURES: dict[Config, tuple[str, ...]] = {
    Config.DEBUG: ("dev_tools", "automation"),
    Config.DEVELOPMENT: ("dev_tools", "automation"),
    Config.TEST: ("automation",),
    Config.SHIPPING: (),
}

_EDITOR_FEATURES: tuple[str, ...] = ("editor", "dev_tools", "automation")


@dataclass(frozen=True)
class BuildSpec:
    target: Target
    config: Config
    profiling: bool = False
    """Adds the `profiling` feature (Tracy zones; connect a Tracy 0.15 viewer)."""

    def __post_init__(self) -> None:
        if self.target is Target.EDITOR and self.config not in EDITOR_CONFIGS:
            allowed = ", ".join(c.value for c in EDITOR_CONFIGS)
            raise FeError(
                f"editor builds exist only in {allowed} configs (got '{self.config.value}')"
            )

    @property
    def profile(self) -> str:
        return CARGO_PROFILE[self.config]

    @property
    def features(self) -> tuple[str, ...]:
        base = (
            _EDITOR_FEATURES if self.target is Target.EDITOR else _STANDALONE_FEATURES[self.config]
        )
        return (*base, "profiling") if self.profiling else base

    def feature_args(self) -> list[str]:
        """Explicit feature selection: never rely on a crate's default features."""
        args = ["--no-default-features"]
        if self.features:
            args += ["--features", ",".join(self.features)]
        return args

    def target_dir(self, target_root: Path) -> Path:
        """Separate target dirs per build target, so editor and packaged builds never share
        (or overwrite) artifacts built with different features."""
        suffix = "-profiling" if self.profiling else ""
        return target_root / f"{self.target.value}{suffix}"

    def exe_path(self, target_root: Path, project_name: str) -> Path:
        profile_dir = _PROFILE_DIR.get(self.profile, self.profile)
        return self.target_dir(target_root) / profile_dir / exe_name(project_name)


def parse_target(value: str) -> Target:
    try:
        return Target(value)
    except ValueError as e:
        raise FeError(f"unknown target '{value}'") from e


def parse_config(value: str) -> Config:
    try:
        return Config(value)
    except ValueError as e:
        raise FeError(f"unknown config '{value}'") from e
