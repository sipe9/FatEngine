"""Generates the `ImportedScene` stage (M3.10): a small glTF 2.0 scene the helmet and the suit
stand on. Run from anywhere; it rewrites `stage.gltf`, `stage.bin` and `stage_floor.png` next
to this file (deterministic output).

    python projects/SampleGame/SourceArt/Stage/make_stage.py

The scene exercises what the glTF importer and the cook must carry through to both run modes:
a node hierarchy with translations and a rotation, a mesh shared by two nodes, a mesh with two
primitives (two materials), a repeating base color texture, and factor-only materials.
"""

from __future__ import annotations

import json
import math
import struct
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent


def box(size: tuple[float, float, float], center: tuple[float, float, float], uv_scale: float):
    """24 vertices (flat normals), 36 indices; UVs span each face's size times `uv_scale`."""
    sx, sy, sz = (s / 2 for s in size)
    cx, cy, cz = center
    faces = [
        # normal, u axis, v axis (unit vectors), half extents along normal/u/v
        ((1, 0, 0), (0, 0, -1), (0, -1, 0)),
        ((-1, 0, 0), (0, 0, 1), (0, -1, 0)),
        ((0, 1, 0), (1, 0, 0), (0, 0, 1)),
        ((0, -1, 0), (1, 0, 0), (0, 0, -1)),
        ((0, 0, 1), (1, 0, 0), (0, -1, 0)),
        ((0, 0, -1), (-1, 0, 0), (0, -1, 0)),
    ]
    half = (sx, sy, sz)
    positions: list[float] = []
    normals: list[float] = []
    uvs: list[float] = []
    indices: list[int] = []
    for n, u, v in faces:
        hn = sum(abs(a) * h for a, h in zip(n, half, strict=True))
        hu = sum(abs(a) * h for a, h in zip(u, half, strict=True))
        hv = sum(abs(a) * h for a, h in zip(v, half, strict=True))
        base = len(positions) // 3
        for su, sv in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
            p = [
                c + n[i] * hn + u[i] * hu * su + v[i] * hv * sv
                for i, c in enumerate((cx, cy, cz))
            ]
            positions += p
            normals += list(n)
            uvs += [(su + 1) * hu * uv_scale, (sv + 1) * hv * uv_scale]
        # Counter-clockwise seen from outside (glTF front faces).
        indices += [base, base + 2, base + 1, base, base + 3, base + 2]
    return positions, normals, uvs, indices


def checker_png(size: int, cells: int) -> bytes:
    """A grey checker, sRGB RGB8."""
    rows = []
    for y in range(size):
        row = bytearray([0])
        for x in range(size):
            light = ((x * cells // size) + (y * cells // size)) % 2 == 0
            row += bytes((168, 168, 164) if light else (92, 92, 96))
        rows.append(bytes(row))
    raw = b"".join(rows)

    def chunk(kind: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
        )

    header = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


class Builder:
    def __init__(self) -> None:
        self.bin = bytearray()
        self.views: list[dict[str, object]] = []
        self.accessors: list[dict[str, object]] = []

    def _view(self, data: bytes, target: int) -> int:
        while len(self.bin) % 4:
            self.bin.append(0)
        self.views.append(
            {"buffer": 0, "byteOffset": len(self.bin), "byteLength": len(data), "target": target}
        )
        self.bin += data
        return len(self.views) - 1

    def floats(self, values: list[float], width: int, kind: str, bounds: bool = False) -> int:
        view = self._view(struct.pack(f"<{len(values)}f", *values), 34962)
        accessor: dict[str, object] = {
            "bufferView": view,
            "componentType": 5126,
            "count": len(values) // width,
            "type": kind,
        }
        if bounds:
            columns = [values[i::width] for i in range(width)]
            accessor["min"] = [min(c) for c in columns]
            accessor["max"] = [max(c) for c in columns]
        self.accessors.append(accessor)
        return len(self.accessors) - 1

    def indices(self, values: list[int]) -> int:
        view = self._view(struct.pack(f"<{len(values)}H", *values), 34963)
        self.accessors.append(
            {"bufferView": view, "componentType": 5123, "count": len(values), "type": "SCALAR"}
        )
        return len(self.accessors) - 1

    def primitive(self, geometry, material: int) -> dict[str, object]:
        positions, normals, uvs, indices = geometry
        return {
            "attributes": {
                "POSITION": self.floats(positions, 3, "VEC3", bounds=True),
                "NORMAL": self.floats(normals, 3, "VEC3"),
                "TEXCOORD_0": self.floats(uvs, 2, "VEC2"),
            },
            "indices": self.indices(indices),
            "material": material,
        }


def main() -> None:
    b = Builder()
    floor, stone, trim = range(3)
    materials = [
        {
            "name": "Floor",
            "pbrMetallicRoughness": {
                "baseColorTexture": {"index": 0},
                "metallicFactor": 0.0,
                "roughnessFactor": 0.85,
            },
        },
        {
            "name": "Stone",
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.55, 0.53, 0.5, 1.0],
                "metallicFactor": 0.0,
                "roughnessFactor": 0.7,
            },
        },
        {
            "name": "Trim",
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.95, 0.72, 0.35, 1.0],
                "metallicFactor": 1.0,
                "roughnessFactor": 0.35,
            },
        },
    ]
    meshes = [
        {"name": "Floor", "primitives": [b.primitive(box((8, 0.2, 6), (0, -0.1, 0), 0.5), floor)]},
        {
            "name": "Pedestal",
            "primitives": [
                b.primitive(box((1.0, 0.9, 1.0), (0, 0.45, 0), 1.0), stone),
                b.primitive(box((1.1, 0.1, 1.1), (0, 0.95, 0), 1.0), trim),
            ],
        },
    ]
    turn = math.radians(45) / 2
    nodes = [
        {"name": "Stage", "children": [1, 2]},
        {"name": "Floor", "mesh": 0},
        {"name": "Pedestals", "children": [3, 4]},
        {"name": "PedestalLeft", "mesh": 1, "translation": [-1.6, 0.0, 0.0]},
        {
            "name": "PedestalRight",
            "mesh": 1,
            "translation": [1.6, 0.0, 0.0],
            "rotation": [0.0, math.sin(turn), 0.0, math.cos(turn)],
        },
    ]
    write(HERE / "stage_floor.png", checker_png(64, 8))
    write(HERE / "stage.bin", bytes(b.bin))
    gltf = {
        "asset": {"version": "2.0", "generator": "FatEngine make_stage.py"},
        "scene": 0,
        "scenes": [{"name": "Stage", "nodes": [0]}],
        "nodes": nodes,
        "meshes": meshes,
        "materials": materials,
        "textures": [{"source": 0, "sampler": 0}],
        "images": [{"uri": "stage_floor.png"}],
        "samplers": [{"wrapS": 10497, "wrapT": 10497}],
        "buffers": [{"uri": "stage.bin", "byteLength": len(b.bin)}],
        "bufferViews": b.views,
        "accessors": b.accessors,
    }
    write(HERE / "stage.gltf", (json.dumps(gltf, indent=1) + "\n").encode("utf-8"))


def write(path: Path, data: bytes) -> None:
    """Writes `data` unless the file already holds it (the PNG is an LFS lockable file, kept
    read-only until locked: an unchanged one is left alone)."""
    if path.exists() and path.read_bytes() == data:
        return
    path.write_bytes(data)


if __name__ == "__main__":
    main()
