"""The DirectStorage runtime (runtime-io-and-packaging.md): Microsoft's redistributable
`dstorage.dll` and `dstoragecore.dll`, fetched from NuGet at a pinned version and hash into
`target/thirdparty` (never committed), and staged next to packaged executables.

The engine loads them at runtime and falls back to its own I/O threads without them, so a
failed download is a warning, not an error. Distributing a game with these DLLs carries the
conditions of their license (`LICENSE.txt` beside them: end-user terms that protect Microsoft,
and an indemnity)."""

import hashlib
import io
import shutil
import sys
import urllib.request
import zipfile
from pathlib import Path

VERSION = "1.2.2"  # must match fe_io::dstorage::DLL_VERSION
PACKAGE_SHA256 = "25cab8bce31d6a044caaa255b416b22d91e47fe98916a631d9f7cb7017fc011d"
URL = f"https://www.nuget.org/api/v2/package/Microsoft.Direct3D.DirectStorage/{VERSION}"
DLLS = ("dstorage.dll", "dstoragecore.dll")
EXTRA = ("LICENSE.txt", "distributable_files.txt")


def runtime_dir(root: Path) -> Path:
    """Where the runtime lives (the path fe_io's and the GPU tests' defaults expect)."""
    return root / "target" / "thirdparty" / f"directstorage-{VERSION}"


def present(root: Path) -> bool:
    return all((runtime_dir(root) / dll).is_file() for dll in DLLS)


def extract(package: bytes, dest: Path) -> None:
    """Checks the package hash and extracts the x64 DLLs and the license into `dest`."""
    digest = hashlib.sha256(package).hexdigest()
    if digest != PACKAGE_SHA256:
        raise ValueError(f"DirectStorage package hash {digest} is not the pinned {PACKAGE_SHA256}")
    dest.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(io.BytesIO(package)) as archive:
        for name in DLLS:
            (dest / name).write_bytes(archive.read(f"native/bin/x64/{name}"))
        for name in EXTRA:
            (dest / name).write_bytes(archive.read(name))


def ensure(root: Path) -> Path | None:
    """The runtime directory, downloading the pinned package if needed; `None` (with a
    warning) if it cannot be fetched."""
    if present(root):
        return runtime_dir(root)
    print(f"» fetching the DirectStorage runtime {VERSION} from NuGet", file=sys.stderr)
    try:
        with urllib.request.urlopen(URL, timeout=60) as response:
            package = response.read()
        extract(package, runtime_dir(root))
    except (OSError, ValueError, KeyError, zipfile.BadZipFile) as e:
        print(f"warning: no DirectStorage runtime ({e}); I/O uses threads", file=sys.stderr)
        return None
    return runtime_dir(root)


def stage(root: Path, dest: Path) -> bool:
    """Copies the runtime next to a staged executable; whether it was there to copy."""
    if not present(root):
        return False
    for name in DLLS:
        shutil.copy2(runtime_dir(root) / name, dest / name)
    return True
