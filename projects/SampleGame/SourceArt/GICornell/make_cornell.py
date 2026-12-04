"""Generates the `GICornell` source art (M7.9, a global illumination exit demo). Run from anywhere;
it rewrites the files next to this file (deterministic output).

    python projects/SampleGame/SourceArt/GICornell/make_cornell.py

`cornell.gltf` / `cornell.bin`: the Cornell box (Cornell University Program of Computer
Graphics' measured geometry, the usual RGB approximations of its reflectances and light; the
same box as `fe_ref::scenes::cornell_box`) at ten times its size, a 5.5 m room, so probe GI's
ordinary spacings resolve it. Emission is radiance, so the image is the same at any scale.

- White floor, ceiling and back wall, a red wall at +X and a green one at x = 0, open towards
  -Z where the camera stands. Each is a solid 0.2 m slab behind the measured inner face: probe
  GI expects walls with thickness (one-sided walls of no thickness let probes behind them light
  the room; `docs/features/global-illumination.md`), and the inside is the measured box.
- The short and the tall block (white).
- The light: a 1.3 x 1.05 m panel 1 cm below the ceiling, emitting (17, 12, 4) nits downwards
  (`KHR_materials_emissive_strength`).

Every surface is Lambertian-looking (roughness 1, no metal). Faces point into the room, and out
of the blocks. Import without turning it (`--forward -z`): the file's axes are the world's.
"""

from __future__ import annotations

import json
import struct
from pathlib import Path

HERE = Path(__file__).resolve().parent
# Metres per millimetre of the measured box, times ten.
SCALE = 0.01
# The walls', floor's and ceiling's thickness behind their inner faces (millimetres of the
# measured box: 0.2 m at this scale).
WALL = 20.0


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

    def mesh(self, name: str, positions, normals, indices, material: int) -> None:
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
        self.nodes.append({"name": name, "mesh": len(self.meshes) - 1})

    def material(self, name: str, base, emissive=None) -> int:
        m: dict = {
            "name": name,
            "pbrMetallicRoughness": {
                "baseColorFactor": [*base, 1.0],
                "metallicFactor": 0.0,
                "roughnessFactor": 1.0,
            },
        }
        if emissive is not None:
            # glTF's factor ends at 1: the brightest channel's value goes to the strength.
            strength = max(emissive)
            m["emissiveFactor"] = [c / strength for c in emissive]
            m["extensions"] = {"KHR_materials_emissive_strength": {"emissiveStrength": strength}}
        self.materials.append(m)
        return len(self.materials) - 1

    def write(self) -> None:
        document = {
            "asset": {"version": "2.0", "generator": "FatEngine make_cornell.py"},
            "extensionsUsed": ["KHR_materials_emissive_strength"],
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


def sub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def dot(a, b):
    return sum(x * y for x, y in zip(a, b))


def normalize(a):
    length = dot(a, a) ** 0.5
    return (a[0] / length, a[1] / length, a[2] / length)


def quads(corners_mm, towards=None, away=None):
    """Flat quads (corners in millimetres, in order around the quad), each facing `towards` a
    point or `away` from one (millimetres): positions, normals and counter-clockwise indices."""
    positions, normals, indices = [], [], []
    for corners in corners_mm:
        q = [tuple(c * SCALE for c in corner) for corner in corners]
        n = normalize(cross(sub(q[1], q[0]), sub(q[3], q[0])))
        centre = tuple(sum(c[i] for c in q) / 4 for i in range(3))
        target = tuple(c * SCALE for c in (towards or away))
        facing = dot(n, sub(target, centre))
        if (facing < 0) == (towards is not None):
            q = [q[0], q[3], q[2], q[1]]
            n = (-n[0], -n[1], -n[2])
        base = len(positions) // 3
        for p in q:
            positions += p
            normals += n
        indices += [base, base + 1, base + 2, base, base + 2, base + 3]
    return positions, normals, indices


def slab(inner, towards, thickness):
    """A solid wall: its inner face (corners in millimetres) facing `towards`, `thickness`
    millimetres deep behind it, every face pointing out of the slab."""
    q = [tuple(c * SCALE for c in corner) for corner in inner]
    n = normalize(cross(sub(q[1], q[0]), sub(q[3], q[0])))
    centre = tuple(sum(c[i] for c in inner) / 4 for i in range(3))
    if dot(n, sub(towards, centre)) < 0:
        n = (-n[0], -n[1], -n[2])
    outer = [tuple(c[i] - n[i] * thickness for i in range(3)) for c in inner]
    faces = [list(inner), list(outer)]
    for i in range(4):
        j = (i + 1) % 4
        faces.append([inner[i], inner[j], outer[j], outer[i]])
    middle = tuple(centre[i] - n[i] * thickness / 2 for i in range(3))
    return quads(faces, away=middle)


def block(top, height):
    """A block's four walls and its top, from the top's corners (millimetres)."""
    faces = [[(x, height, z) for x, z in top]]
    for i in range(4):
        (x0, z0), (x1, z1) = top[i], top[(i + 1) % 4]
        faces.append([(x0, 0.0, z0), (x0, height, z0), (x1, height, z1), (x1, 0.0, z1)])
    centre = (sum(x for x, _ in top) / 4, height / 2, sum(z for _, z in top) / 4)
    return quads(faces, away=centre)


def merge(parts):
    """One mesh's positions, normals and indices from several."""
    positions, normals, indices = [], [], []
    for p, n, i in parts:
        base = len(positions) // 3
        positions += p
        normals += n
        indices += [base + k for k in i]
    return positions, normals, indices


def cornell() -> None:
    g = Gltf("GICornell", "cornell.bin")
    white = g.material("White", (0.725, 0.71, 0.68))
    red = g.material("Red", (0.63, 0.065, 0.05))
    green = g.material("Green", (0.14, 0.45, 0.091))
    light = g.material("Light", (0.78, 0.78, 0.78), emissive=(17.0, 12.0, 4.0))
    inside = (278.0, 274.0, 280.0)
    room = [
        # Floor, ceiling, back wall.
        [(552.8, 0.0, 0.0), (0.0, 0.0, 0.0), (0.0, 0.0, 559.2), (549.6, 0.0, 559.2)],
        [(556.0, 548.8, 0.0), (556.0, 548.8, 559.2), (0.0, 548.8, 559.2), (0.0, 548.8, 0.0)],
        [(549.6, 0.0, 559.2), (0.0, 0.0, 559.2), (0.0, 548.8, 559.2), (556.0, 548.8, 559.2)],
    ]
    g.mesh("Room", *merge(slab(face, inside, WALL) for face in room), white)
    green_wall = [(0.0, 0.0, 559.2), (0.0, 0.0, 0.0), (0.0, 548.8, 0.0), (0.0, 548.8, 559.2)]
    g.mesh("GreenWall", *slab(green_wall, inside, WALL), green)
    red_wall = [(552.8, 0.0, 0.0), (549.6, 0.0, 559.2), (556.0, 548.8, 559.2), (556.0, 548.8, 0.0)]
    g.mesh("RedWall", *slab(red_wall, inside, WALL), red)
    g.mesh("ShortBlock", *block([(130.0, 65.0), (82.0, 225.0), (240.0, 272.0), (290.0, 114.0)], 165.0), white)
    g.mesh("TallBlock", *block([(423.0, 247.0), (265.0, 296.0), (314.0, 456.0), (472.0, 406.0)], 330.0), white)
    panel = [[(343.0, 548.7, 227.0), (343.0, 548.7, 332.0), (213.0, 548.7, 332.0), (213.0, 548.7, 227.0)]]
    g.mesh("Light", *quads(panel, towards=(278.0, 0.0, 280.0)), light)
    g.write()


if __name__ == "__main__":
    cornell()
