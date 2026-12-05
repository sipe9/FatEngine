"""Generates the `GIInterior` source art (M7.9, a global illumination exit demo). Run from
anywhere; it rewrites the files next to this file (deterministic output).

    python projects/SampleGame/SourceArt/GIInterior/make_interior.py

`interior.gltf` / `interior.bin`: a room lit through a small window, with a door to the outside.
Metres, +Y up; import without turning it (`--forward -z`): the file's axes are the world's.

- **The room:** 6 x 3 x 5 m inside (x 0 to 6, z 0 to 5), its walls, floor and ceiling solid
  0.25 m boxes (probe GI expects walls with thickness).
- **The window:** a 1 x 1 m opening in the west wall (x = 0), its sill 1.1 m up, centred at
  z = 2.5; the sun comes through it from the west.
- **The door:** a 1 x 2.1 m opening in the south wall (z = 5) from x = 3.8 to 4.8, and the
  `Door` node: a 5 cm leaf in the opening whose node origin is its hinge (x = 3.8 at the wall's
  middle), so turning the node about +Y swings it into the room. SampleGame opens it.
- **Outside:** a 40 x 40 m ground, its top 2 cm below the floor (not coplanar with it), so the
  sun and sky bounce in through the door.
- **Furniture** (boxes): a sofa against the north wall, a table in the middle, a bookshelf on
  the east wall, and a lamp fitting on the ceiling (the map's point light hangs under it).

Materials are factor-only and rough (roughness 0.9, no metal) except the table top (0.35, a
little gloss).

No two boxes share a face: where pieces meet they overlap by `OVERLAP` (5 mm) instead. Faces
that touch back to back (a wall standing on the floor, the door leaf in its jambs) make every
ray that reaches them a tie between a front and a back face, which the BVH's build order
decides: probes inside geometry then see different back-face shares run to run, relocate
differently, and the probe GI is not deterministic. Overlapping faces cross inside the solid
instead.
"""

from __future__ import annotations

import json
import struct
from pathlib import Path

HERE = Path(__file__).resolve().parent
WALL = 0.25
ROOM = (6.0, 3.0, 5.0)
WINDOW = {"z0": 2.0, "z1": 3.0, "y0": 1.1, "y1": 2.1}
DOOR = {"x0": 3.8, "x1": 4.8, "y1": 2.1}
DOOR_LEAF = 0.05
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
            "asset": {"version": "2.0", "generator": "FatEngine make_interior.py"},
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


def interior() -> None:
    g = Gltf("GIInterior", "interior.bin")
    white = g.material("Plaster", (0.75, 0.73, 0.7))
    ceiling = g.material("Ceiling", (0.8, 0.8, 0.78))
    floor = g.material("Floor", (0.45, 0.3, 0.18))
    ground = g.material("Ground", (0.28, 0.3, 0.24))
    sofa = g.material("Sofa", (0.6, 0.1, 0.08))
    shelf = g.material("Shelf", (0.12, 0.2, 0.5))
    table = g.material("Table", (0.55, 0.52, 0.45), roughness=0.35)
    door = g.material("Door", (0.6, 0.45, 0.3))
    lamp = g.material("Lamp", (0.9, 0.9, 0.88))
    w, h, d = ROOM
    t = WALL
    e = OVERLAP
    # The floor and ceiling stop `e` inside the walls' outer faces, so the walls reaching into
    # them share no face with their sides either.
    g.mesh("Floor", boxes(((e - t, -t, e - t), (w + t - e, 0.0, d + t - e))), floor)
    g.mesh("Ceiling", boxes(((e - t, h, e - t), (w + t - e, h + t, d + t - e))), ceiling)
    win = WINDOW
    # Every piece reaches `e` into the floor and the ceiling, and into the pieces beside it.
    walls = [
        # North (z = 0) and east (x = 6), whole.
        ((-t, -e, -t), (w + t, h + e, 0.0)),
        ((w, -e, -e), (w + t, h + e, d + e)),
        # West (x = 0) around the window.
        ((-t, -e, -e), (0.0, h + e, win["z0"])),
        ((-t, -e, win["z1"]), (0.0, h + e, d + e)),
        ((-t, -e, win["z0"] - e), (0.0, win["y0"], win["z1"] + e)),
        ((-t, win["y1"], win["z0"] - e), (0.0, h + e, win["z1"] + e)),
        # South (z = 5) around the door.
        ((-t, -e, d), (DOOR["x0"], h + e, d + t)),
        ((DOOR["x1"], -e, d), (w + t, h + e, d + t)),
        ((DOOR["x0"] - e, DOOR["y1"], d), (DOOR["x1"] + e, h + e, d + t)),
    ]
    g.mesh("Walls", boxes(*walls), white)
    g.mesh("Ground", boxes(((-20.0, -0.3, -20.0), (20.0, -0.02, 20.0))), ground)
    # The leaf in its node's frame: the hinge at the origin, closed along +X, reaching `e` into
    # the jambs, the lintel and the floor.
    width = DOOR["x1"] - DOOR["x0"]
    leaf = ((-e, -e, -DOOR_LEAF / 2), (width + e, DOOR["y1"] + e, DOOR_LEAF / 2))
    g.mesh("Door", boxes(leaf), door, translation=(DOOR["x0"], 0.0, d + t / 2))
    # Furniture reaches `e` into the floor, the walls and the ceiling it stands against.
    g.mesh(
        "Sofa",
        boxes(((1.2, -e, -e), (3.4, 0.45, 0.9)), ((1.2, 0.45 - e, -e), (3.4, 0.9, 0.25))),
        sofa,
    )
    g.mesh(
        "Table",
        boxes(
            ((2.2, 0.7, 2.0), (3.8, 0.75, 3.0)),
            ((2.3, -e, 2.1), (2.4, 0.7 + e, 2.2)),
            ((3.6, -e, 2.1), (3.7, 0.7 + e, 2.2)),
            ((2.3, -e, 2.8), (2.4, 0.7 + e, 2.9)),
            ((3.6, -e, 2.8), (3.7, 0.7 + e, 2.9)),
        ),
        table,
    )
    g.mesh("Shelf", boxes(((5.6, -e, 1.0), (6.0 + e, 2.0, 2.6))), shelf)
    g.mesh("Lamp", boxes(((2.8, 2.85, 2.3), (3.2, 3.0 + e, 2.7))), lamp)
    g.write()


if __name__ == "__main__":
    interior()
