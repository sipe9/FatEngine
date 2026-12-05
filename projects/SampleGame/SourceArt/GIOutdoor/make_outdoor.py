"""Generates the `GIOutdoor` source art (M7.9, a global illumination exit demo). Run from
anywhere; it rewrites the files next to this file (deterministic output).

    python projects/SampleGame/SourceArt/GIOutdoor/make_outdoor.py

`outdoor.gltf` / `outdoor.bin`: a courtyard with a hall on its north side, after the
`LightingLab` hall (M6.9), built for probe GI: every wall, slab and column is a solid box.
Metres, +Y up, -Z north; import without turning it (`--forward -z`): the file's axes are the
world's.

- **The courtyard:** a 120 x 120 m ground slab centred on the origin (its edge stays below the
  horizon), its top at y = 0.
- **The hall:** 20 m wide, 6 m deep and 5 m high inside (x -10 to 10, z -14 to -8), open to
  the south, its walls and roof 0.3 m thick.
- **The portico:** the roof runs on 3 m south of the hall's opening (to z = -5) on five
  columns, so the ground under it and the hall behind see only part of the sky.
- **A terracotta wall** 3 m high along the courtyard's east side (x = 8), which bounces warm
  light onto the ground in the afternoon, a white sphere on a plinth and a blue block.

Materials are factor-only and rough (roughness 0.9, no metal) except the sphere (0.5).

No two boxes share a face: where pieces meet they overlap by `OVERLAP` (5 mm) instead (see
`GIInterior/make_interior.py`: faces that touch back to back make ray hits ties that the BVH's
build order decides).
"""

from __future__ import annotations

import json
import math
import struct
from pathlib import Path

HERE = Path(__file__).resolve().parent
WALL = 0.3
HALL = {"x0": -10.0, "x1": 10.0, "z0": -14.0, "z1": -8.0, "h": 5.0}
PORTICO_Z = -5.0
COLUMN = 0.4
OVERLAP = 0.005


class Gltf:
    def __init__(self, name: str, bin_name: str) -> None:
        self.name = name
        self.bin_name = bin_name
        self.blob = bytearray()
        self.views: list[dict] = []
        self.accessors: list[dict] = []
        self.meshes: list[dict] = []
        self.nodes: list[dict] = []
        self.materials: list[dict] = []

    def view(self, data: bytes, target: int) -> int:
        while len(self.blob) % 4:
            self.blob.append(0)
        self.views.append(
            {"buffer": 0, "byteOffset": len(self.blob), "byteLength": len(data), "target": target}
        )
        self.blob.extend(data)
        return len(self.views) - 1

    def accessor(self, values: list[float], kind: str, count: int, minmax: bool = False) -> int:
        acc = {
            "bufferView": self.view(struct.pack(f"<{len(values)}f", *values), 34962),
            "componentType": 5126,
            "count": count,
            "type": kind,
        }
        if minmax:
            acc["min"] = [min(values[i::3]) for i in range(3)]
            acc["max"] = [max(values[i::3]) for i in range(3)]
        self.accessors.append(acc)
        return len(self.accessors) - 1

    def mesh(self, name: str, geometry, material: int, translation=None) -> None:
        positions, normals, indices = geometry
        count = len(positions) // 3
        attrs = {
            "POSITION": self.accessor(positions, "VEC3", count, True),
            "NORMAL": self.accessor(normals, "VEC3", count),
        }
        self.accessors.append(
            {
                "bufferView": self.view(struct.pack(f"<{len(indices)}I", *indices), 34963),
                "componentType": 5125,
                "count": len(indices),
                "type": "SCALAR",
            }
        )
        primitive = {"attributes": attrs, "indices": len(self.accessors) - 1, "material": material}
        self.meshes.append({"name": name, "primitives": [primitive]})
        node: dict = {"name": name, "mesh": len(self.meshes) - 1}
        if translation is not None:
            node["translation"] = list(translation)
        self.nodes.append(node)

    def material(self, name: str, base, roughness: float = 0.9) -> int:
        self.materials.append(
            {
                "name": name,
                "pbrMetallicRoughness": {
                    "baseColorFactor": [*base, 1.0],
                    "metallicFactor": 0.0,
                    "roughnessFactor": roughness,
                },
            }
        )
        return len(self.materials) - 1

    def write(self) -> None:
        document = {
            "asset": {"version": "2.0", "generator": "FatEngine make_outdoor.py"},
            "scene": 0,
            "scenes": [{"name": self.name, "nodes": list(range(len(self.nodes)))}],
            "nodes": self.nodes,
            "meshes": self.meshes,
            "materials": self.materials,
            "accessors": self.accessors,
            "bufferViews": self.views,
            "buffers": [{"uri": self.bin_name, "byteLength": len(self.blob)}],
        }
        (HERE / self.bin_name).write_bytes(bytes(self.blob))
        path = HERE / f"{Path(self.bin_name).stem}.gltf"
        path.write_text(json.dumps(document, indent=1) + "\n", encoding="utf-8", newline="\n")


def boxes(*extents):
    """Axis-aligned boxes, each `((x0, y0, z0), (x1, y1, z1))`: six outward faces apiece."""
    positions, normals, indices = [], [], []
    for lo, hi in extents:
        for axis in range(3):
            for side in (0, 1):
                n = [0.0, 0.0, 0.0]
                n[axis] = 1.0 if side else -1.0
                u, v = (axis + 1) % 3, (axis + 2) % 3
                corners = []
                for a, b in ((0, 0), (1, 0), (1, 1), (0, 1)):
                    p = [0.0, 0.0, 0.0]
                    p[axis] = hi[axis] if side else lo[axis]
                    p[u] = hi[u] if a else lo[u]
                    p[v] = hi[v] if b else lo[v]
                    corners.append(p)
                # (u, v, axis) is right-handed: counter-clockwise seen from +axis.
                if not side:
                    corners.reverse()
                base = len(positions) // 3
                for p in corners:
                    positions += p
                    normals += n
                indices += [base, base + 1, base + 2, base, base + 2, base + 3]
    return positions, normals, indices


def sphere(center, radius: float, rings: int = 24, segments: int = 48):
    """A UV sphere: smooth normals (the GI gather's upsampling weighs curved surfaces too)."""
    positions, normals, indices = [], [], []
    for r in range(rings + 1):
        theta = math.pi * r / rings
        for s in range(segments + 1):
            phi = 2.0 * math.pi * s / segments
            n = (math.sin(theta) * math.cos(phi), math.cos(theta), -math.sin(theta) * math.sin(phi))
            positions += [c + radius * k for c, k in zip(center, n)]
            normals += list(n)
    for r in range(rings):
        for s in range(segments):
            a = r * (segments + 1) + s
            b = a + segments + 1
            indices += [a, b, a + 1, a + 1, b, b + 1]
    return positions, normals, indices


def outdoor() -> None:
    g = Gltf("GIOutdoor", "outdoor.bin")
    ground = g.material("Ground", (0.42, 0.4, 0.36))
    plaster = g.material("Plaster", (0.75, 0.72, 0.68))
    roof = g.material("Roof", (0.5, 0.5, 0.5))
    column = g.material("Column", (0.8, 0.78, 0.74))
    terracotta = g.material("Terracotta", (0.65, 0.26, 0.12))
    white = g.material("Sphere", (0.8, 0.8, 0.8), roughness=0.5)
    blue = g.material("Block", (0.15, 0.25, 0.55))
    t = WALL
    e = OVERLAP
    x0, x1, z0, z1, h = HALL["x0"], HALL["x1"], HALL["z0"], HALL["z1"], HALL["h"]
    g.mesh("Ground", boxes(((-60.0, -0.3, -60.0), (60.0, 0.0, 60.0))), ground)
    # Every wall reaches `e` into the ground and the roof, and the side walls into the back one,
    # their outer faces `e` inside its ends.
    g.mesh(
        "Walls",
        boxes(
            ((x0 - t, -e, z0 - t), (x1 + t, h + e, z0)),
            ((x0 - t + e, -e, z0 - e), (x0, h + e, z1)),
            ((x1, -e, z0 - e), (x1 + t - e, h + e, z1)),
        ),
        plaster,
    )
    # The roof stops inside the walls' outer faces (no face shared with their sides).
    g.mesh(
        "Roof",
        boxes(((x0 - t + 2 * e, h, z0 - t + e), (x1 + t - 2 * e, h + t, PORTICO_Z))),
        roof,
    )
    columns = []
    for i in range(5):
        cx = x0 + 0.5 + i * (x1 - x0 - 1.0) / 4.0
        cz = PORTICO_Z - 0.3
        columns.append(
            ((cx - COLUMN / 2, -e, cz - COLUMN / 2), (cx + COLUMN / 2, h + e, cz + COLUMN / 2))
        )
    g.mesh("Columns", boxes(*columns), column)
    g.mesh("Terracotta", boxes(((8.0, -e, -4.5), (8.4, 3.0, 7.0))), terracotta)
    g.mesh("Plinth", boxes(((1.4, -e, 0.4), (2.6, 0.6, 1.6))), column)
    # The sphere sinks 2 cm into the plinth (a tangent point would be a tie).
    g.mesh("Sphere", sphere((2.0, 1.38, 1.0), 0.8), white)
    g.mesh("Block", boxes(((-3.5, -e, -0.5), (-2.5, 2.0, 0.5))), blue)
    g.write()


if __name__ == "__main__":
    outdoor()
