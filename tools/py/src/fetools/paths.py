"""Repository layout."""

import os
from pathlib import Path

from fetools.errors import FeError


def _is_root(path: Path) -> bool:
    return (
        (path / "Cargo.toml").is_file()
        and (path / "engine").is_dir()
        and (path / "tools" / "py").is_dir()
    )


def repo_root() -> Path:
    """The FatEngine repository root (override with FE_ROOT)."""
    env = os.environ.get("FE_ROOT")
    if env:
        root = Path(env).resolve()
        if not _is_root(root):
            raise FeError(f"FE_ROOT={env} is not a FatEngine repository root")
        return root
    for candidate in Path(__file__).resolve().parents:
        if _is_root(candidate):
            return candidate
    raise FeError("could not locate the FatEngine repository root (set FE_ROOT)")


def target_root(root: Path) -> Path:
    """Cargo target directory root used by `fe` builds of game projects."""
    return root / "target"


def staged_root(root: Path) -> Path:
    """Where `fe package` stages packaged builds."""
    return root / "Staged"


def exe_name(name: str) -> str:
    return f"{name}.exe" if os.name == "nt" else name
