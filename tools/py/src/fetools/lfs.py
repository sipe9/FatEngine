"""Git LFS hygiene (D-012): files matching LFS patterns must be stored in LFS, and large files
must not be committed as plain Git blobs."""

from collections.abc import Iterable, Mapping
from pathlib import Path

from fetools import proc
from fetools.errors import FeError

MAX_PLAIN_BLOB_BYTES = 1024 * 1024


def parse_check_attr_z(output: str) -> dict[str, str]:
    """Parses `git check-attr -z filter --stdin` output: path NUL attr NUL value NUL ..."""
    parts = output.split("\0")
    result: dict[str, str] = {}
    for i in range(0, len(parts) - 2, 3):
        path, _attr, value = parts[i], parts[i + 1], parts[i + 2]
        result[path] = value
    return result


def violations(
    tracked: Iterable[str],
    filter_attr: Mapping[str, str],
    lfs_files: set[str],
    sizes: Mapping[str, int],
    max_plain: int = MAX_PLAIN_BLOB_BYTES,
) -> list[str]:
    problems: list[str] = []
    for path in tracked:
        wants_lfs = filter_attr.get(path) == "lfs"
        in_lfs = path in lfs_files
        if wants_lfs and not in_lfs:
            problems.append(f"{path}: matches an LFS pattern but is committed as a plain blob")
        elif not wants_lfs and sizes.get(path, 0) > max_plain:
            problems.append(f"{path}: {sizes[path]} bytes; files over 1 MiB must use Git LFS")
    return problems


def check(root: Path) -> list[str]:
    files = proc.capture(["git", "ls-files", "-z"], cwd=root)
    if files.returncode != 0:
        raise FeError(f"git ls-files failed: {files.stderr.strip()}")
    tracked = [p for p in files.stdout.split("\0") if p]
    if not tracked:
        return []

    attrs = proc.capture(
        ["git", "check-attr", "-z", "--stdin", "filter"],
        cwd=root,
        stdin_text="\0".join(tracked) + "\0",
    )
    if attrs.returncode != 0:
        raise FeError(f"git check-attr failed: {attrs.stderr.strip()}")

    lfs = proc.capture(["git", "lfs", "ls-files", "--name-only"], cwd=root)
    if lfs.returncode != 0:
        raise FeError(f"git lfs ls-files failed: {lfs.stderr.strip()}")

    sizes = {p: (root / p).stat().st_size for p in tracked if (root / p).is_file()}
    return violations(
        tracked,
        parse_check_attr_z(attrs.stdout),
        {line.strip() for line in lfs.stdout.splitlines() if line.strip()},
        sizes,
    )
