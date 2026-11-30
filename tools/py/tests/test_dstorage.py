"""DirectStorage runtime fetching and staging (without the network)."""

import hashlib
import io
import zipfile
from pathlib import Path

import pytest

from fetools import dstorage


def _package() -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        for name in dstorage.DLLS:
            z.writestr(f"native/bin/x64/{name}", b"dll " + name.encode())
        for name in dstorage.EXTRA:
            z.writestr(name, b"text")
    return buf.getvalue()


def test_extract_refuses_a_package_with_another_hash(tmp_path: Path) -> None:
    with pytest.raises(ValueError, match="hash"):
        dstorage.extract(_package(), tmp_path / "out")
    assert not (tmp_path / "out" / "dstorage.dll").exists()


def test_extract_takes_the_x64_dlls_and_license(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    package = _package()
    monkeypatch.setattr(dstorage, "PACKAGE_SHA256", hashlib.sha256(package).hexdigest())
    dstorage.extract(package, tmp_path / "out")
    assert (tmp_path / "out" / "dstorage.dll").read_bytes() == b"dll dstorage.dll"
    assert (tmp_path / "out" / "LICENSE.txt").is_file()


def test_stage_copies_only_when_present(tmp_path: Path) -> None:
    root = tmp_path / "repo"
    dest = tmp_path / "staged"
    dest.mkdir()
    assert not dstorage.stage(root, dest)
    runtime = dstorage.runtime_dir(root)
    runtime.mkdir(parents=True)
    for name in dstorage.DLLS:
        (runtime / name).write_bytes(b"x")
    assert dstorage.present(root)
    assert dstorage.stage(root, dest)
    assert sorted(p.name for p in dest.iterdir()) == sorted(dstorage.DLLS)
