"""Generates the `VTGallery` source art (M5.7, the M5 exit demo): very large textures for
virtual texturing and the glTF hall that shows them. Run from anywhere; it rewrites the files
next to this file (deterministic output).

    python projects/SampleGame/SourceArt/VTGallery/make_gallery.py

- `panel_<n>.png` (4): `SIZE` x `SIZE` indexed-colour images. Every 128-texel tile (a virtual
  texture tile) has its own colour, split into 16 x 16 cells by a 2-texel grid, with a bright
  frame every 1024 texels: wherever the camera looks, a wrong or misplaced tile shows, and
  every mip level has structure. Flat runs keep the PNGs small (about 1 MB each).
- `floor_ao.png`: an `SIZE` x `SIZE` gray occlusion map (nested squares) for the floor, so the
  floor's material is a stack of two virtual textures (base colour and occlusion).
- `gallery.gltf` / `gallery.bin`: a hall 12 m wide, 48 m long and 8 m high; each surface
  repeats its panel (the floor 4 times along the hall, the long walls 6 times), so the tile
  borders wrap too.

`SIZE` is 8192: the cooker holds an image as linear float RGBA (16 bytes a texel), so 16K
textures need stripe-wise processing first (STATUS open items).
"""

from __future__ import annotations

import json
import struct
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent

#: Texels across each panel (square, a power of two: a virtual texture).
SIZE = 8192
PANELS = 4
#: Palette entries per panel (the rest: grid and frame colours).
COLORS = 240
TILE = 128
CELL = TILE // 16


def hsv(h: float, s: float, v: float) -> tuple[int, int, int]:
    c = v * s
    x = c * (1 - abs((h / 60) % 2 - 1))
    m = v - c
    r, g, b = [(c, x, 0), (x, c, 0), (0, c, x), (0, x, c), (x, 0, c), (c, 0, x)][int(h // 60) % 6]
    return (int((r + m) * 255), int((g + m) * 255), int((b + m) * 255))


def palette(seed: int) -> list[tuple[int, int, int]]:
    """`COLORS` muted colours, distinct per panel, then the grid and frame colours."""
    out = []
    state = (seed * 2654435761) % 2**31 or 1
    for _ in range(COLORS):
        state = (state * 1103515245 + 12345) % 2**31
        out.append(hsv(state % 360, 0.35 + (state >> 9) % 40 / 100.0, 0.45 + (state >> 15) % 35 / 100.0))
    out += [(30, 30, 34)] * (255 - COLORS)
    out.append((235, 225, 200))
    return out


def chunk(kind: bytes, data: bytes) -> bytes:
    return (
        struct.pack(">I", len(data))
        + kind
        + data
        + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    )


def write_png(path: Path, size: int, color_type: int, rows, pal: list | None = None) -> None:
    """An 8-bit PNG (`color_type` 3: indexed with `pal`, 0: gray) from an iterator of rows."""
    compressor = zlib.compressobj(9)
    data = bytearray()
    for row in rows:
        data += compressor.compress(b"\x00" + row)
    data += compressor.flush()
    parts = [b"\x89PNG\r\n\x1a\n", chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, color_type, 0, 0, 0))]
    if pal is not None:
        parts.append(chunk(b"PLTE", b"".join(bytes(c) for c in pal)))
    parts += [chunk(b"IDAT", bytes(data)), chunk(b"IEND", b"")]
    path.write_bytes(b"".join(parts))


def panel_rows(size: int, seed: int):
    grid, frame = COLORS, 255
    tiles = size // TILE
    for y in range(size):
        if y % 1024 < 6:
            yield bytes([frame]) * size
            continue
        ty = y // TILE
        on_grid = y % CELL < 2
        row = bytearray()
        for tx in range(tiles):
            c = (tx * 7 + ty * 13 + seed * 31 + (tx * ty) % 5) % COLORS
            segment = bytes([grid]) * TILE if on_grid else (bytes([grid, grid]) + bytes([c]) * (CELL - 2)) * 16
            if tx % 8 == 0:
                segment = bytes([frame]) * 6 + segment[6:]
            row += segment
        yield bytes(row)


def ao_rows(size: int):
    """Nested squares every 256 texels, light to dark and back."""
    for y in range(size):
        row = bytearray(size)
        for x0 in range(0, size, 256):
            # Distance to the nearest square edge in this 256 block, in rings of 32 texels.
            ring_y = min(y % 256, 255 - y % 256)
            for x in range(x0, x0 + 256):
                d = min(ring_y, min(x % 256, 255 - x % 256)) // 32
                row[x] = 140 + d * 28
        yield bytes(row)


def quad(corner, u_axis, v_axis, normal, uv_repeat):
    """4 vertices (position, normal, uv) and 6 indices, counter-clockwise seen from the normal."""
    positions, normals, uvs = [], [], []
    for su, sv in ((0, 0), (1, 0), (1, 1), (0, 1)):
        positions += [corner[i] + u_axis[i] * su + v_axis[i] * sv for i in range(3)]
        normals += list(normal)
        uvs += [su * uv_repeat[0], sv * uv_repeat[1]]
    return positions, normals, uvs, [0, 2, 1, 0, 3, 2]


def gallery() -> None:
    w, length, h = 12.0, 48.0, 8.0
    surfaces = [
        # name, corner, u axis, v axis, normal, uv repeat, material
        ("Floor", (-w / 2, 0.0, length / 2), (w, 0, 0), (0, 0, -length), (0, 1, 0), (1.0, 4.0), 0),
        ("WallLeft", (-w / 2, h, length / 2), (0, 0, -length), (0, -h, 0), (1, 0, 0), (6.0, 1.0), 1),
        ("WallRight", (w / 2, h, -length / 2), (0, 0, length), (0, -h, 0), (-1, 0, 0), (6.0, 1.0), 2),
        ("WallEnd", (-w / 2, h, -length / 2), (w, 0, 0), (0, -h, 0), (0, 0, 1), (1.5, 1.0), 3),
        ("WallStart", (w / 2, h, length / 2), (-w, 0, 0), (0, -h, 0), (0, 0, -1), (1.5, 1.0), 3),
    ]
    blob = bytearray()
    views, accessors, meshes, nodes = [], [], [], []

    def view(data: bytes, target: int) -> int:
        while len(blob) % 4:
            blob.append(0)
        views.append({"buffer": 0, "byteOffset": len(blob), "byteLength": len(data), "target": target})
        blob.extend(data)
        return len(views) - 1

    for name, corner, u, v, n, repeat, material in surfaces:
        # Counter-clockwise seen from the side the normal faces (glTF front faces): (0, 1, 2)
        # when u x v points along the normal, (0, 2, 1) otherwise.
        cross = (u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0])
        p, nn, uv, idx = quad(corner, u, v, n, repeat)
        if sum(cross[i] * n[i] for i in range(3)) > 0:
            idx = [0, 1, 2, 0, 2, 3]
        attrs = {}
        for key, values, kind, count in (("POSITION", p, "VEC3", 4), ("NORMAL", nn, "VEC3", 4), ("TEXCOORD_0", uv, "VEC2", 4)):
            vw = view(struct.pack(f"<{len(values)}f", *values), 34962)
            acc = {"bufferView": vw, "componentType": 5126, "count": count, "type": kind}
            if key == "POSITION":
                acc["min"] = [min(p[i::3]) for i in range(3)]
                acc["max"] = [max(p[i::3]) for i in range(3)]
            accessors.append(acc)
            attrs[key] = len(accessors) - 1
        accessors.append({"bufferView": view(struct.pack("<6I", *idx), 34963), "componentType": 5125, "count": 6, "type": "SCALAR"})
        meshes.append({"name": name, "primitives": [{"attributes": attrs, "indices": len(accessors) - 1, "material": material}]})
        nodes.append({"name": name, "mesh": len(meshes) - 1})

    images = [{"uri": f"panel_{i}.png"} for i in range(PANELS)] + [{"uri": "floor_ao.png"}]
    textures = [{"source": i, "sampler": 0} for i in range(len(images))]
    materials = []
    for i in range(PANELS):
        m = {
            "name": f"Panel{i}",
            "pbrMetallicRoughness": {"baseColorTexture": {"index": i}, "metallicFactor": 0.0, "roughnessFactor": 0.8},
        }
        if i == 0:
            m["occlusionTexture"] = {"index": PANELS}
        materials.append(m)
    document = {
        "asset": {"version": "2.0", "generator": "FatEngine make_gallery.py"},
        "scene": 0,
        "scenes": [{"name": "VTGallery", "nodes": list(range(len(nodes)))}],
        "nodes": nodes,
        "meshes": meshes,
        "materials": materials,
        "textures": textures,
        "images": images,
        "samplers": [{"wrapS": 10497, "wrapT": 10497}],
        "accessors": accessors,
        "bufferViews": views,
        "buffers": [{"uri": "gallery.bin", "byteLength": len(blob)}],
    }
    (HERE / "gallery.bin").write_bytes(bytes(blob))
    (HERE / "gallery.gltf").write_text(json.dumps(document, indent=1) + "\n", encoding="utf-8", newline="\n")


if __name__ == "__main__":
    for n in range(PANELS):
        path = HERE / f"panel_{n}.png"
        write_png(path, SIZE, 3, panel_rows(SIZE, n), palette(n + 1))
        print(f"{path.name}: {SIZE}x{SIZE}, {path.stat().st_size:,} bytes")
    path = HERE / "floor_ao.png"
    write_png(path, SIZE, 0, ao_rows(SIZE))
    print(f"{path.name}: {SIZE}x{SIZE}, {path.stat().st_size:,} bytes")
    gallery()
    print("gallery.gltf: 5 surfaces, 4 panels, 1 occlusion map")
