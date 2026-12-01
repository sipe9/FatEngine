"""Generates the `VGeoField` source art (M4.7, the M4 exit demo): two high-polygon meshes
instanced over a large field, and a flat ground. Run from anywhere; it rewrites `field.gltf`,
`field.bin`, `ground.gltf` and `ground.bin` next to this file (deterministic output).

    python projects/SampleGame/SourceArt/VGeoField/make_field.py

- `field.gltf` (imported with virtual geometry on):
  - `Rock`: an icosphere subdivided 7 times (327,680 triangles), displaced by fractal value
    noise down to a few centimetres, so every LOD level has detail to drop.
  - `Column`: a fluted column (262,144 triangles on its shaft, plus a base and capital) with
    ring mouldings and fine surface noise.
  - `FIELD`×`FIELD` nodes on a jittered grid, each a rock or a column with its own yaw and
    scale: about 1.2 billion source triangles through two shared meshes.
- `ground.gltf` (a regular mesh): the plane the field stands on.

Normals are left to the importer (smooth, area weighted); there are no UVs (factor-only
materials).
"""

from __future__ import annotations

import json
import math
import struct
from pathlib import Path

HERE = Path(__file__).resolve().parent

#: Grid size: FIELD × FIELD instances.
FIELD = 64
#: Metres between grid cells.
SPACING = 7.0
#: Seed of the placement and the noise.
SEED = 2027


class Rng:
    """xorshift64*: deterministic and the same in every Python."""

    def __init__(self, seed: int) -> None:
        self.state = (seed * 0x9E3779B97F4A7C15 + 1) & 0xFFFFFFFFFFFFFFFF

    def next_u64(self) -> int:
        x = self.state
        x ^= (x >> 12) & 0xFFFFFFFFFFFFFFFF
        x ^= (x << 25) & 0xFFFFFFFFFFFFFFFF
        x ^= (x >> 27) & 0xFFFFFFFFFFFFFFFF
        self.state = x
        return (x * 0x2545F4914F6CDD1D) & 0xFFFFFFFFFFFFFFFF

    def uniform(self, lo: float = 0.0, hi: float = 1.0) -> float:
        return lo + (hi - lo) * ((self.next_u64() >> 11) / float(1 << 53))


class ValueNoise:
    """3D value noise with smoothstep interpolation over a 256-entry lattice."""

    def __init__(self, seed: int) -> None:
        rng = Rng(seed)
        perm = list(range(256))
        for i in range(255, 0, -1):
            j = rng.next_u64() % (i + 1)
            perm[i], perm[j] = perm[j], perm[i]
        self.perm = perm + perm
        self.values = [rng.uniform(-1.0, 1.0) for _ in range(256)]

    def sample(self, x: float, y: float, z: float) -> float:
        p, v = self.perm, self.values
        xi, yi, zi = math.floor(x), math.floor(y), math.floor(z)
        fx, fy, fz = x - xi, y - yi, z - zi
        xi, yi, zi = xi & 255, yi & 255, zi & 255
        u = fx * fx * (3 - 2 * fx)
        w = fy * fy * (3 - 2 * fy)
        t = fz * fz * (3 - 2 * fz)

        def corner(dx: int, dy: int, dz: int) -> float:
            return v[p[p[p[xi + dx] + yi + dy] + zi + dz]]

        x00 = corner(0, 0, 0) + u * (corner(1, 0, 0) - corner(0, 0, 0))
        x10 = corner(0, 1, 0) + u * (corner(1, 1, 0) - corner(0, 1, 0))
        x01 = corner(0, 0, 1) + u * (corner(1, 0, 1) - corner(0, 0, 1))
        x11 = corner(0, 1, 1) + u * (corner(1, 1, 1) - corner(0, 1, 1))
        y0 = x00 + w * (x10 - x00)
        y1 = x01 + w * (x11 - x01)
        return y0 + t * (y1 - y0)

    def fbm(self, x: float, y: float, z: float, octaves: int, lacunarity: float = 2.03) -> float:
        total, amplitude, frequency = 0.0, 0.5, 1.0
        for _ in range(octaves):
            total += amplitude * self.sample(x * frequency, y * frequency, z * frequency)
            amplitude *= 0.5
            frequency *= lacunarity
        return total


def icosphere(subdivisions: int) -> tuple[list[tuple[float, float, float]], list[int]]:
    """A unit icosphere: shared vertices, counter-clockwise triangles seen from outside."""
    t = (1.0 + math.sqrt(5.0)) / 2.0
    raw = [
        (-1, t, 0), (1, t, 0), (-1, -t, 0), (1, -t, 0),
        (0, -1, t), (0, 1, t), (0, -1, -t), (0, 1, -t),
        (t, 0, -1), (t, 0, 1), (-t, 0, -1), (-t, 0, 1),
    ]  # fmt: skip
    verts = [normalize(v) for v in raw]
    faces = [
        (0, 11, 5), (0, 5, 1), (0, 1, 7), (0, 7, 10), (0, 10, 11),
        (1, 5, 9), (5, 11, 4), (11, 10, 2), (10, 7, 6), (7, 1, 8),
        (3, 9, 4), (3, 4, 2), (3, 2, 6), (3, 6, 8), (3, 8, 9),
        (4, 9, 5), (2, 4, 11), (6, 2, 10), (8, 6, 7), (9, 8, 1),
    ]  # fmt: skip
    for _ in range(subdivisions):
        cache: dict[tuple[int, int], int] = {}

        def midpoint(a: int, b: int) -> int:
            key = (a, b) if a < b else (b, a)
            found = cache.get(key)
            if found is not None:
                return found
            va, vb = verts[a], verts[b]
            verts.append(normalize(((va[0] + vb[0]) / 2, (va[1] + vb[1]) / 2, (va[2] + vb[2]) / 2)))
            cache[key] = len(verts) - 1
            return cache[key]

        next_faces = []
        for a, b, c in faces:
            ab, bc, ca = midpoint(a, b), midpoint(b, c), midpoint(c, a)
            next_faces += [(a, ab, ca), (b, bc, ab), (c, ca, bc), (ab, bc, ca)]
        faces = next_faces
    return verts, [i for f in faces for i in f]


def normalize(v: tuple[float, float, float]) -> tuple[float, float, float]:
    length = math.sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
    return (v[0] / length, v[1] / length, v[2] / length)


def rock(noise: ValueNoise) -> tuple[list[tuple[float, float, float]], list[int]]:
    """About 3 m across and 1.7 m high, resting on y = 0."""
    verts, indices = icosphere(7)
    out = []
    for x, y, z in verts:
        # Broad lumps, then ridges and pitting down to centimetres.
        lumps = noise.fbm(x * 1.3 + 11.0, y * 1.3, z * 1.3, 3)
        detail = noise.fbm(x * 9.0, y * 9.0 + 5.0, z * 9.0, 5)
        r = 1.0 + 0.32 * lumps + 0.045 * detail
        px, py, pz = x * r * 1.5, y * r * 0.95, z * r * 1.35
        out.append((px, py, pz))
    lowest = min(p[1] for p in out)
    # Sink it slightly so it sits in the ground rather than on a point.
    sink = lowest + 0.25
    return [(p[0], p[1] - sink, p[2]) for p in out], indices


def column(noise: ValueNoise) -> tuple[list[tuple[float, float, float]], list[int]]:
    """A 6 m fluted column, radius about 0.45 m, standing on y = 0: a lathe of `SEGMENTS`
    around by `RINGS` up, closed by a cap at each end."""
    segments, rings, height = 512, 256, 6.0
    flutes = 20

    def profile(h: float) -> float:
        """Radius at height fraction h: a base, an entasis shaft and a capital."""
        if h < 0.06:
            return 0.62 - 0.10 * (h / 0.06)
        if h > 0.92:
            return 0.46 + 0.20 * ((h - 0.92) / 0.08) ** 0.5
        shaft = (h - 0.06) / 0.86
        return 0.47 - 0.06 * shaft * shaft + 0.015 * math.sin(math.pi * shaft)

    verts: list[tuple[float, float, float]] = []
    for j in range(rings + 1):
        h = j / rings
        y = h * height
        base_r = profile(h)
        on_shaft = 0.06 <= h <= 0.92
        # Ring mouldings near the ends.
        moulding = 0.02 * max(0.0, math.cos(h * math.pi * 60.0)) if not on_shaft else 0.0
        # Flutes fade in and out over a few rings at the shaft's ends (no step in the surface).
        fade = min(1.0, max(0.0, (h - 0.06) / 0.03), max(0.0, (0.92 - h) / 0.03))
        for i in range(segments):
            a = 2.0 * math.pi * i / segments
            ca, sa = math.cos(a), math.sin(a)
            flute = -0.025 * fade * abs(math.sin(a * flutes / 2.0)) ** 0.6
            wear = 0.006 * noise.fbm(ca * 6.0, y * 4.0, sa * 6.0, 4)
            r = base_r + flute + moulding + wear
            verts.append((r * ca, y, r * sa))
    indices: list[int] = []
    for j in range(rings):
        for i in range(segments):
            a = j * segments + i
            b = j * segments + (i + 1) % segments
            c = a + segments
            d = b + segments
            # Counter-clockwise seen from outside (angle grows from +X towards +Z).
            indices += [a, c, b, b, c, d]
    # Caps: a fan around a centre vertex at each end.
    bottom = len(verts)
    verts.append((0.0, 0.0, 0.0))
    top = len(verts)
    verts.append((0.0, height, 0.0))
    last = rings * segments
    for i in range(segments):
        n = (i + 1) % segments
        indices += [bottom, i, n]
        indices += [top, last + n, last + i]
    return verts, indices


def quat_yaw(angle: float) -> list[float]:
    return [0.0, math.sin(angle / 2.0), 0.0, math.cos(angle / 2.0)]


def pack_mesh(
    blob: bytearray,
    views: list[dict],
    accessors: list[dict],
    verts: list[tuple[float, float, float]],
    indices: list[int],
) -> tuple[int, int]:
    """Appends positions and indices; returns their accessor indices."""

    def view(data: bytes, target: int) -> int:
        while len(blob) % 4:
            blob.append(0)
        views.append(
            {"buffer": 0, "byteOffset": len(blob), "byteLength": len(data), "target": target}
        )
        blob.extend(data)
        return len(views) - 1

    flat = [c for v in verts for c in v]
    pos_view = view(struct.pack(f"<{len(flat)}f", *flat), 34962)
    lo = [min(v[k] for v in verts) for k in range(3)]
    hi = [max(v[k] for v in verts) for k in range(3)]
    accessors.append(
        {
            "bufferView": pos_view,
            "componentType": 5126,
            "count": len(verts),
            "type": "VEC3",
            "min": [round(x, 6) for x in lo],
            "max": [round(x, 6) for x in hi],
        }
    )
    position = len(accessors) - 1
    idx_view = view(struct.pack(f"<{len(indices)}I", *indices), 34963)
    accessors.append(
        {"bufferView": idx_view, "componentType": 5125, "count": len(indices), "type": "SCALAR"}
    )
    return position, len(accessors) - 1


def material(name: str, color: tuple[float, float, float], roughness: float) -> dict:
    return {
        "name": name,
        "pbrMetallicRoughness": {
            "baseColorFactor": [*color, 1.0],
            "metallicFactor": 0.0,
            "roughnessFactor": roughness,
        },
    }


def write_gltf(name: str, document: dict, blob: bytearray) -> None:
    (HERE / f"{name}.bin").write_bytes(bytes(blob))
    document["buffers"] = [{"uri": f"{name}.bin", "byteLength": len(blob)}]
    text = json.dumps(document, indent=1, sort_keys=False) + "\n"
    (HERE / f"{name}.gltf").write_text(text, encoding="utf-8", newline="\n")


def field() -> int:
    """Writes field.gltf/bin; returns the source triangle count of the placed instances."""
    noise = ValueNoise(SEED)
    blob = bytearray()
    views: list[dict] = []
    accessors: list[dict] = []
    meshes = []
    triangles = []
    for mesh_name, (verts, indices), mat in (
        ("Rock", rock(noise), 0),
        ("Column", column(noise), 1),
    ):
        position, index = pack_mesh(blob, views, accessors, verts, indices)
        meshes.append(
            {
                "name": mesh_name,
                "primitives": [
                    {"attributes": {"POSITION": position}, "indices": index, "material": mat}
                ],
            }
        )
        triangles.append(len(indices) // 3)

    rng = Rng(SEED)
    nodes = []
    total = 0
    half = (FIELD - 1) * SPACING / 2.0
    for gz in range(FIELD):
        for gx in range(FIELD):
            is_column = rng.uniform() < 0.3
            x = gx * SPACING - half + rng.uniform(-0.3, 0.3) * SPACING
            z = gz * SPACING - half + rng.uniform(-0.3, 0.3) * SPACING
            yaw = rng.uniform(0.0, 2.0 * math.pi)
            scale = rng.uniform(0.8, 1.25) if is_column else rng.uniform(0.6, 1.6)
            mesh = 1 if is_column else 0
            total += triangles[mesh]
            nodes.append(
                {
                    "name": f"{'Column' if is_column else 'Rock'}_{gx}_{gz}",
                    "mesh": mesh,
                    "translation": [round(x, 4), 0.0, round(z, 4)],
                    "rotation": [round(c, 6) for c in quat_yaw(yaw)],
                    "scale": [round(scale, 4)] * 3,
                }
            )
    document = {
        "asset": {"version": "2.0", "generator": "FatEngine make_field.py"},
        "scene": 0,
        "scenes": [{"name": "VGeoField", "nodes": list(range(len(nodes)))}],
        "nodes": nodes,
        "meshes": meshes,
        "materials": [
            material("Rock", (0.42, 0.38, 0.33), 0.85),
            material("Column", (0.78, 0.75, 0.68), 0.55),
        ],
        "accessors": accessors,
        "bufferViews": views,
    }
    write_gltf("field", document, blob)
    print(
        f"field.gltf: Rock {triangles[0]:,} and Column {triangles[1]:,} triangles, "
        f"{len(nodes):,} instances, {total:,} source triangles"
    )
    return total


def ground() -> None:
    size = FIELD * SPACING / 2.0 + 20.0
    verts = [(-size, 0.0, -size), (size, 0.0, -size), (size, 0.0, size), (-size, 0.0, size)]
    # Counter-clockwise seen from above (+Y).
    indices = [0, 3, 2, 0, 2, 1]
    blob = bytearray()
    views: list[dict] = []
    accessors: list[dict] = []
    position, index = pack_mesh(blob, views, accessors, verts, indices)
    document = {
        "asset": {"version": "2.0", "generator": "FatEngine make_field.py"},
        "scene": 0,
        "scenes": [{"name": "Ground", "nodes": [0]}],
        "nodes": [{"name": "Ground", "mesh": 0}],
        "meshes": [
            {
                "name": "Ground",
                "primitives": [
                    {"attributes": {"POSITION": position}, "indices": index, "material": 0}
                ],
            }
        ],
        "materials": [material("Ground", (0.24, 0.26, 0.21), 0.95)],
        "accessors": accessors,
        "bufferViews": views,
    }
    write_gltf("ground", document, blob)


if __name__ == "__main__":
    field()
    ground()
