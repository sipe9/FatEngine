"""Game project discovery (`projects/<Name>/<Name>.fproject`)."""

import tomllib
from dataclasses import dataclass
from pathlib import Path

from fetools.errors import FeError
from fetools.tomlutil import table


@dataclass(frozen=True)
class Project:
    name: str
    dir: Path
    guid: str
    startup_map: str

    @property
    def manifest(self) -> Path:
        return self.dir / "Cargo.toml"


def load(root: Path, name: str) -> Project:
    project_dir = root / "projects" / name
    path = project_dir / f"{name}.fproject"
    if not path.is_file():
        raise FeError(f"project '{name}' not found (expected {path})")
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as e:
        raise FeError(f"invalid project file {path}: {e}") from e
    return parse(data, project_dir, path)


def parse(data: dict[str, object], project_dir: Path, path: Path) -> Project:
    section = table(data.get("project"))
    if section is None:
        raise FeError(f"{path}: missing [project] section")
    fields: dict[str, str] = {}
    for key in ("name", "guid", "startup_map"):
        value = section.get(key)
        if not isinstance(value, str) or not value:
            raise FeError(f"{path}: project.{key} must be a non-empty string")
        fields[key] = value
    if fields["name"] != project_dir.name:
        raise FeError(f"{path}: project.name '{fields['name']}' must match its folder")
    return Project(
        name=fields["name"],
        dir=project_dir,
        guid=fields["guid"],
        startup_map=fields["startup_map"],
    )
