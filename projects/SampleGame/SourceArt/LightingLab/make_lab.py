"""Generates the `LightingLab` source art (M6.9, the M6 exit demo). Run from anywhere; it
rewrites the files next to this file (deterministic output).

    python projects/SampleGame/SourceArt/LightingLab/make_lab.py

Three glTF scenes, imported separately (the importer's virtual flags apply to a whole import):

- `lab.gltf` / `lab.bin` (regular meshes): a hall on the north side of a courtyard (a back wall of
  normal-mapped bricks, plastered side walls, a roof; open to the south), and two rows of six
  material spheres on plinths: a dielectric (red) and a metal (gold), roughness 0.05 to 1 from
  west to east. Every mesh carries tangents (the brick wall's normal map needs them).
- `floor.gltf` / `floor.bin` (imported with `--virtual-texture on`): the 40 x 40 m courtyard
  floor repeating `stone.png`, a 4096² texture of 1 m flagstones (a virtual texture).
- `sculpture.gltf` / `sculpture.bin` (imported with `--virtual-geometry on`): a rippled torus of
  120,000 triangles standing in the hall, polished copper.

Textures: `bricks_color.png` and `bricks_normal.png` (1024², green-up), `stone.png` (4096²).
The world: +Y up, north -Z, the courtyard centred on the origin.
"""

from __future__ import annotations

import json
import math
import struct
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent


# --------------------------------------------------------------------------------------------
# PNG


def chunk(kind: bytes, data: bytes) -> bytes:
    return (
        struct.pack(">I", len(data))
        + kind
        + data
        + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    )


def write_png(path: Path, size: int, rows) -> None:
    """An 8-bit RGB PNG from an iterator of `size` rows of `3 * size` bytes."""
    compressor = zlib.compressobj(9)
    data = bytearray()
    for row in rows:
        data += compressor.compress(b"\x00" + row)
    data += compressor.flush()
    header = chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0))
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n" + header + chunk(b"IDAT", bytes(data)) + chunk(b"IEND", b"")
    )


def lcg(seed: int):
    state = (seed * 2654435761) % 2**31 or 1
    while True:
        state = (state * 1103515245 + 12345) % 2**31
        yield state / 2**31


# Bricks: 1024² texels, 8 courses of 4 bricks (a running bond), mortar 12 texels wide.
BRICK_SIZE = 1024
COURSE = BRICK_SIZE // 8
BRICK = BRICK_SIZE // 4
MORTAR = 12
BEVEL = 10


def brick_height(x: int, y: int) -> float:
    """1 on a brick's face, 0 in the mortar, a bevel between."""
    course = y // COURSE
    offset = (BRICK // 2) * (course % 2)
    bx = (x + offset) % BRICK
    by = y % COURSE
    edge = min(bx, BRICK - 1 - bx, by, COURSE - 1 - by) - MORTAR / 2
    return max(0.0, min(1.0, edge / BEVEL))


def brick_tint(x: int, y: int) -> tuple[int, int, int]:
    course = y // COURSE
    index = ((x + (BRICK // 2) * (course % 2)) // BRICK) % 4 + course * 4
    v = ((index * 2654435761) >> 7) % 1000 / 1000.0
    return (int(150 + 50 * v), int(70 + 25 * v), int(55 + 20 * v))


def bricks_color_rows():
    for y in range(BRICK_SIZE):
        row = bytearray()
        for x in range(BRICK_SIZE):
            if brick_height(x, y) <= 0.0:
                row += bytes((196, 190, 178))
            else:
                row += bytes(brick_tint(x, y))
        yield bytes(row)


def bricks_normal_rows():
    """Green-up tangent-space normals of the brick height field (bevels 4 mm deep per texel)."""
    strength = 3.0
    for y in range(BRICK_SIZE):
        row = bytearray()
        for x in range(BRICK_SIZE):
            dx = brick_height((x + 1) % BRICK_SIZE, y) - brick_height((x - 1) % BRICK_SIZE, y)
            dy = brick_height(x, (y + 1) % BRICK_SIZE) - brick_height(x, (y - 1) % BRICK_SIZE)
            # Image rows go down; the map's +Y (green) is up the image.
            n = (-dx * strength * 0.5, dy * strength * 0.5, 1.0)
            length = math.sqrt(sum(c * c for c in n))
            row += bytes(int((c / length * 0.5 + 0.5) * 255 + 0.5) for c in n)
        yield bytes(row)


# Flagstones: 4096² texels, 8 x 8 stones of 512 texels with a 10-texel grout joint.
STONE_SIZE = 4096
STONE = 512
GROUT = 10


def stone_rows():
    tints = []
    rand = lcg(11)
    for _ in range(64):
        v = next(rand)
        w = next(rand)
        tints.append(
            bytes((int(118 + 40 * v), int(112 + 36 * v + 6 * w), int(100 + 30 * v + 12 * w)))
        )
    grout = bytes((70, 68, 64))
    for y in range(STONE_SIZE):
        sy = y // STONE
        in_joint = y % STONE < GROUT
        # Fine grain: every 4th row a little darker, every 32nd a faint crack line.
        shade = 0.92 if y % 4 == 0 else (0.85 if y % 37 == 0 else 1.0)
        row = bytearray()
        for sx in range(STONE_SIZE // STONE):
            if in_joint:
                row += grout * STONE
                continue
            t = tints[(sy * 8 + sx) % 64]
            t = bytes(int(c * shade) for c in t)
            row += grout * GROUT + t * (STONE - GROUT)
        yield bytes(row)


# --------------------------------------------------------------------------------------------
# glTF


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
        self.images: list[dict] = []
        self.textures: list[dict] = []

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

    def geometry(self, positions, normals, tangents, uvs, indices) -> dict:
        """Accessors of one primitive's geometry (shared by meshes that differ in material)."""
        count = len(positions) // 3
        attrs = {
            "POSITION": self.accessor(positions, "VEC3", count, True),
            "NORMAL": self.accessor(normals, "VEC3", count),
            "TANGENT": self.accessor(tangents, "VEC4", count),
            "TEXCOORD_0": self.accessor(uvs, "VEC2", count),
        }
        self.accessors.append(
            {
                "bufferView": self.view(struct.pack(f"<{len(indices)}I", *indices), 34963),
                "componentType": 5125,
                "count": len(indices),
                "type": "SCALAR",
            }
        )
        return {"attributes": attrs, "indices": len(self.accessors) - 1}

    def mesh(self, name: str, geometry: dict, material: int) -> int:
        self.meshes.append({"name": name, "primitives": [dict(geometry, material=material)]})
        return len(self.meshes) - 1

    def node(self, name: str, mesh: int, translation=(0.0, 0.0, 0.0)) -> None:
        node = {"name": name, "mesh": mesh}
        if any(translation):
            node["translation"] = list(translation)
        self.nodes.append(node)

    def material(
        self,
        name: str,
        base=(1.0, 1.0, 1.0),
        metallic=0.0,
        roughness=0.8,
        color_texture=None,
        normal_texture=None,
    ) -> int:
        pbr: dict = {
            "baseColorFactor": [*base, 1.0],
            "metallicFactor": metallic,
            "roughnessFactor": roughness,
        }
        if color_texture is not None:
            pbr["baseColorTexture"] = {"index": color_texture}
        m: dict = {"name": name, "pbrMetallicRoughness": pbr}
        if normal_texture is not None:
            m["normalTexture"] = {"index": normal_texture}
        self.materials.append(m)
        return len(self.materials) - 1

    def texture(self, uri: str) -> int:
        self.images.append({"uri": uri})
        self.textures.append({"source": len(self.images) - 1, "sampler": 0})
        return len(self.textures) - 1

    def write(self) -> None:
        document = {
            "asset": {"version": "2.0", "generator": "FatEngine make_lab.py"},
            "scene": 0,
            "scenes": [{"name": self.name, "nodes": list(range(len(self.nodes)))}],
            "nodes": self.nodes,
            "meshes": self.meshes,
            "materials": self.materials,
            "accessors": self.accessors,
            "bufferViews": self.views,
            "buffers": [{"uri": self.bin_name, "byteLength": len(self.blob)}],
        }
        if self.textures:
            document["textures"] = self.textures
            document["images"] = self.images
            document["samplers"] = [{"wrapS": 10497, "wrapT": 10497}]
        (HERE / self.bin_name).write_bytes(bytes(self.blob))
        path = HERE / f"{Path(self.bin_name).stem}.gltf"
        path.write_text(json.dumps(document, indent=1) + "\n", encoding="utf-8", newline="\n")


def cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def dot(a, b):
    return sum(x * y for x, y in zip(a, b))


def normalize(a):
    length = math.sqrt(dot(a, a)) or 1.0
    return tuple(x / length for x in a)


def quad(corner, u, v, normal, repeat):
    """A quad from `corner` along `u` and `v` (uv (0, 0) at the corner, v down the image),
    facing `normal`, counter-clockwise seen from it; tangent along u, its sign from v."""
    t = normalize(u)
    w = 1.0 if dot(cross(normal, t), v) > 0 else -1.0
    positions, normals, tangents, uvs = [], [], [], []
    for su, sv in ((0, 0), (1, 0), (1, 1), (0, 1)):
        positions += [corner[i] + u[i] * su + v[i] * sv for i in range(3)]
        normals += list(normal)
        tangents += [*t, w]
        uvs += [su * repeat[0], sv * repeat[1]]
    indices = [0, 1, 2, 0, 2, 3] if dot(cross(u, v), normal) > 0 else [0, 2, 1, 0, 3, 2]
    return positions, normals, tangents, uvs, indices


def merge(parts):
    positions, normals, tangents, uvs, indices = [], [], [], [], []
    for p, n, t, uv, idx in parts:
        base = len(positions) // 3
        positions += p
        normals += n
        tangents += t
        uvs += uv
        indices += [base + i for i in idx]
    return positions, normals, tangents, uvs, indices


def box(center, size):
    """An axis-aligned box: six outward quads."""
    cx, cy, cz = center
    hx, hy, hz = (s / 2 for s in size)
    faces = [
        ((cx - hx, cy + hy, cz + hz), (2 * hx, 0, 0), (0, 0, -2 * hz), (0, 1, 0)),
        ((cx - hx, cy - hy, cz - hz), (2 * hx, 0, 0), (0, 0, 2 * hz), (0, -1, 0)),
        ((cx - hx, cy + hy, cz + hz), (2 * hx, 0, 0), (0, -2 * hy, 0), (0, 0, 1)),
        ((cx + hx, cy + hy, cz - hz), (-2 * hx, 0, 0), (0, -2 * hy, 0), (0, 0, -1)),
        ((cx + hx, cy + hy, cz + hz), (0, 0, -2 * hz), (0, -2 * hy, 0), (1, 0, 0)),
        ((cx - hx, cy + hy, cz - hz), (0, 0, 2 * hz), (0, -2 * hy, 0), (-1, 0, 0)),
    ]
    return merge(quad(c, u, v, n, (1.0, 1.0)) for c, u, v, n in faces)


def sphere(radius: float, rings: int = 32, segments: int = 64):
    """A UV sphere around the origin: u around (+X towards -Z), v from the north pole down."""
    positions, normals, tangents, uvs, indices = [], [], [], [], []
    for r in range(rings + 1):
        theta = math.pi * r / rings
        for s in range(segments + 1):
            phi = 2.0 * math.pi * s / segments
            n = (math.sin(theta) * math.cos(phi), math.cos(theta), -math.sin(theta) * math.sin(phi))
            t = (-math.sin(phi), 0.0, -math.cos(phi))
            # dP/dv points down the sphere; the tangent's sign makes N x T follow it.
            down = (
                math.cos(theta) * math.cos(phi),
                -math.sin(theta),
                -math.cos(theta) * math.sin(phi),
            )
            w = 1.0 if dot(cross(n, t), down) > 0 else -1.0
            positions += [c * radius for c in n]
            normals += list(n)
            tangents += [*t, w]
            uvs += [s / segments, r / rings]
    for r in range(rings):
        for s in range(segments):
            a = r * (segments + 1) + s
            b = a + segments + 1
            indices += [a, b, a + 1, a + 1, b, b + 1]
    return positions, normals, tangents, uvs, indices


def lab() -> None:
    g = Gltf("LightingLab", "lab.bin")
    bricks = g.material(
        "Bricks",
        roughness=0.85,
        color_texture=g.texture("bricks_color.png"),
        normal_texture=g.texture("bricks_normal.png"),
    )
    plaster = g.material("Plaster", base=(0.78, 0.76, 0.72), roughness=0.9)
    stone = g.material("Plinth", base=(0.55, 0.55, 0.56), roughness=0.6)
    # The hall: 20 m wide (x -10..10), 6 m deep (z -14..-8), 5 m high; open to the south.
    back = quad((-10.0, 5.0, -14.0), (20.0, 0, 0), (0, -5.0, 0), (0, 0, 1), (10.0, 2.5))
    g.node("BackWall", g.mesh("BackWall", g.geometry(*back), bricks))
    sides = merge(
        [
            quad((-10.0, 5.0, -14.0), (0, 0, 6.0), (0, -5.0, 0), (1, 0, 0), (1.0, 1.0)),
            quad((10.0, 5.0, -8.0), (0, 0, -6.0), (0, -5.0, 0), (-1, 0, 0), (1.0, 1.0)),
            quad((-10.0, 5.0, -8.0), (20.0, 0, 0), (0, 0, -6.0), (0, -1, 0), (1.0, 1.0)),
            quad((-10.0, 5.0, -14.0), (20.0, 0, 0), (0, 0, 6.0), (0, 1, 0), (1.0, 1.0)),
        ]
    )
    g.node("Hall", g.mesh("Hall", g.geometry(*sides), plaster))
    # Two rows of six spheres on plinths: dielectric (z = -2) and metal (z = +1).
    plinth = g.geometry(*box((0.0, 0.2, 0.0), (0.8, 0.4, 0.8)))
    ball = g.geometry(*sphere(0.5))
    plinth_mesh = g.mesh("Plinth", plinth, stone)
    for row, (z, base, metallic) in enumerate(
        ((-2.0, (0.8, 0.18, 0.12), 0.0), (1.0, (1.0, 0.78, 0.34), 1.0))
    ):
        for i in range(6):
            roughness = round(0.05 + 0.19 * i, 2)
            x = -6.25 + 2.5 * i
            kind = "Dielectric" if metallic == 0.0 else "Metal"
            material = g.material(f"{kind}{i}", base=base, metallic=metallic, roughness=roughness)
            g.node(f"{kind}Sphere{i}", g.mesh(f"{kind}Sphere{i}", ball, material), (x, 0.9, z))
            g.node(f"Plinth{row}{i}", plinth_mesh, (x, 0.0, z))
    g.write()


def floor() -> None:
    g = Gltf("LightingLabFloor", "floor.bin")
    stone = g.material("Flagstones", roughness=0.7, color_texture=g.texture("stone.png"))
    # 40 x 40 m, the texture (8 m) repeated 5 times each way.
    q = quad((-20.0, 0.0, -20.0), (40.0, 0, 0), (0, 0, 40.0), (0, 1, 0), (5.0, 5.0))
    g.node("Floor", g.mesh("Floor", g.geometry(*q), stone))
    g.write()


def sculpture() -> None:
    """A torus standing upright (in the xy plane) whose tube ripples: 300 x 200 quads."""
    g = Gltf("LightingLabSculpture", "sculpture.bin")
    copper = g.material("Copper", base=(0.95, 0.64, 0.54), metallic=1.0, roughness=0.3)
    major, minor = 1.4, 0.45
    centre = (0.0, 2.1, -11.0)
    nu, nv = 300, 200
    positions, normals, tangents, uvs, indices = [], [], [], [], []

    def point(u: float, v: float):
        a, b = 2 * math.pi * u, 2 * math.pi * v
        r = minor * (1.0 + 0.12 * math.sin(7 * a + 3 * b) + 0.05 * math.sin(23 * b))
        ring = (math.cos(a), math.sin(a), 0.0)
        tube = major + r * math.cos(b)
        return (ring[0] * tube + centre[0], ring[1] * tube + centre[1], r * math.sin(b) + centre[2])

    for j in range(nv + 1):
        for i in range(nu + 1):
            u, v = i / nu, j / nv
            p = point(u, v)
            e = 1e-4
            du = [a - b for a, b in zip(point(u + e, v), point(u - e, v))]
            dv = [a - b for a, b in zip(point(u, v + e), point(u, v - e))]
            n = normalize(cross(dv, du))
            t = normalize(du)
            w = 1.0 if dot(cross(n, t), dv) > 0 else -1.0
            positions += list(p)
            normals += list(n)
            tangents += [*t, w]
            uvs += [u, v]
    for j in range(nv):
        for i in range(nu):
            a = j * (nu + 1) + i
            b = a + nu + 1
            indices += [a, a + 1, b, a + 1, b + 1, b]
    g.node(
        "Sculpture",
        g.mesh("Sculpture", g.geometry(positions, normals, tangents, uvs, indices), copper),
    )
    g.write()


if __name__ == "__main__":
    write_png(HERE / "bricks_color.png", BRICK_SIZE, bricks_color_rows())
    write_png(HERE / "bricks_normal.png", BRICK_SIZE, bricks_normal_rows())
    write_png(HERE / "stone.png", STONE_SIZE, stone_rows())
    for name in ("bricks_color.png", "bricks_normal.png", "stone.png"):
        print(f"{name}: {(HERE / name).stat().st_size:,} bytes")
    lab()
    floor()
    sculpture()
    print("lab.gltf, floor.gltf, sculpture.gltf written")
