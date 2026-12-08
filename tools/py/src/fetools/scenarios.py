"""Named ways to look at the engine: a map plus game arguments.

One list for the launcher (`fe launcher`) and the dashboard's showcase renders (`fe dashboard
--render`), so a feature's debug view is written down once. Maps without a curated scenario are
found on disk (`discover_maps`).
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path


@dataclass(frozen=True)
class Scenario:
    id: str
    title: str
    map: str
    # Game arguments beyond the map (feature toggles, debug views).
    args: tuple[str, ...] = ()
    # Launcher grouping.
    group: str = "Maps"
    # Ticks for the dashboard's showcase render; 0 = not rendered there.
    frames: int = 0


LIGHTING = "Lighting & shadows"
VGEO = "Virtual geometry"
VTEX = "Virtual textures"
INSTANCES = "Instances & culling"
ASSETS = "Assets & basics"
GI = "Global illumination"
PHYSICS = "Physics"

SCENARIOS: tuple[Scenario, ...] = (
    # Physics (D-011).
    Scenario(
        "physicslab",
        "PhysicsLab: boxes, balls and cannonballs on Jolt; Space throws, R rewinds 2 s",
        "Maps/PhysicsLab",
        group=PHYSICS,
        frames=560,
    ),
    # Global illumination (M7).
    Scenario(
        "gicornell",
        "GICornell: the Cornell box through probe GI, Medium tier (M7.9)",
        "Maps/GICornell",
        group=GI,
        frames=240,
    ),
    Scenario(
        "gicornell-low",
        "GICornell: the Low tier (--gi-quality low)",
        "Maps/GICornell",
        args=("--gi-quality", "low"),
        group=GI,
    ),
    Scenario(
        "giinterior",
        "GIInterior: window, door, lamp, shut (a 24 s cycle; M7.9)",
        "Maps/GIInterior",
        group=GI,
        frames=240,
    ),
    Scenario(
        "giinterior-lamp-reference",
        "GIInterior: the lamp moment through the reference path tracer (--hold-at 1000)",
        "Maps/GIInterior",
        args=("--hold-at", "1000", "--rt-debug", "reference"),
        group=GI,
    ),
    Scenario(
        "gicornell-reference",
        "GICornell: the reference path tracer (--rt-debug reference)",
        "Maps/GICornell",
        args=("--rt-debug", "reference"),
        group=GI,
    ),
    # Lighting & shadows (M6).
    Scenario(
        "lightinglab",
        "LightingLab: the M6 exit demo (still, pan, spin, dusk)",
        "Maps/LightingLab",
        group=LIGHTING,
        frames=120,
    ),
    Scenario(
        "lightinglab-dusk",
        "LightingLab: the dusk shot, 1,000 lights (from tick 720)",
        "Maps/LightingLab",
        group=LIGHTING,
        frames=900,
    ),
    Scenario(
        "lights1k",
        "Lights1k: 1,000 point lights, clustered culling (M6.3)",
        "Maps/Lights1k",
        group=LIGHTING,
        frames=120,
    ),
    Scenario(
        "lights1k-count",
        "Lights1k: lights per froxel (--light-debug count)",
        "Maps/Lights1k",
        ("--light-debug", "count"),
        group=LIGHTING,
        frames=120,
    ),
    Scenario(
        "vgeofield-shadow-levels",
        "VGeoField: sun shadow clipmap levels (--shadow-debug levels)",
        "Maps/VGeoField",
        ("--shadow-debug", "levels"),
        group=LIGHTING,
        frames=300,
    ),
    Scenario(
        "vgeofield-shadows-off",
        "VGeoField: sun shadows off (compare with the default)",
        "Maps/VGeoField",
        ("--shadows", "off"),
        group=LIGHTING,
    ),
    Scenario(
        "localshadows",
        "LocalShadows: shadowed spot and point lights (M6.5)",
        "Maps/LocalShadows",
        group=LIGHTING,
        frames=120,
    ),
    Scenario(
        "vgeofield-shadow-cache-off",
        "VGeoField: shadow page cache off (every page renders every frame)",
        "Maps/VGeoField",
        ("--shadow-cache", "off"),
        group=LIGHTING,
    ),
    Scenario(
        "vgeofield-hard-shadows",
        "VGeoField: hard shadows, no contact shadows (compare with the default, M6.6)",
        "Maps/VGeoField",
        ("--soft-shadows", "off", "--contact-shadows", "off"),
        group=LIGHTING,
    ),
    Scenario(
        "localshadows-hard",
        "LocalShadows: hard shadows (--soft-shadows off)",
        "Maps/LocalShadows",
        ("--soft-shadows", "off"),
        group=LIGHTING,
    ),
    Scenario(
        "vgeofield-taa-off",
        "VGeoField: temporal antialiasing off (compare with the default, M6.8)",
        "Maps/VGeoField",
        ("--taa", "off"),
        group=LIGHTING,
    ),
    Scenario(
        "vgeofield-upscaled",
        "VGeoField: rendered at 67% and upscaled by TAA (--render-scale 0.67)",
        "Maps/VGeoField",
        ("--render-scale", "0.67"),
        group=LIGHTING,
    ),
    Scenario(
        "vtgallery-shadows",
        "VTGallery: walls shadowing the floor (M6.4)",
        "Maps/VTGallery",
        group=LIGHTING,
    ),
    Scenario(
        "sky",
        "Sky: a physically based atmosphere and height fog on a summer evening (M6.7)",
        "Maps/Sky",
        group=LIGHTING,
        frames=120,
    ),
    Scenario(
        "sky-noon",
        "Sky: the same place at noon (--time-of-day 12)",
        "Maps/Sky",
        ("--time-of-day", "12"),
        group=LIGHTING,
    ),
    Scenario(
        "sky-dusk",
        "Sky: after sunset, the sun below the horizon (--time-of-day 22.5)",
        "Maps/Sky",
        ("--time-of-day", "22.5"),
        group=LIGHTING,
    ),
    Scenario(
        "sky-aces",
        "Sky: the ACES tonemapper instead of AgX (--tonemap aces, M6.8)",
        "Maps/Sky",
        ("--tonemap", "aces"),
        group=LIGHTING,
    ),
    Scenario(
        "sky-fixed-exposure",
        "Sky: a fixed exposure instead of auto exposure (--exposure 15)",
        "Maps/Sky",
        ("--exposure", "15"),
        group=LIGHTING,
    ),
    Scenario(
        "sky-hdr10",
        "Sky: HDR10 output (--hdr hdr10; needs a display with HDR on)",
        "Maps/Sky",
        ("--hdr", "hdr10"),
        group=LIGHTING,
    ),
    Scenario(
        "sky-off",
        "Sky: the uniform sky instead (--atmosphere off --fog off; compare)",
        "Maps/Sky",
        ("--atmosphere", "off", "--fog", "off"),
        group=LIGHTING,
    ),
    # Virtual geometry (M4).
    Scenario(
        "vgeofield",
        "VGeoField: 1.26 billion source triangles of virtual geometry (M4)",
        "Maps/VGeoField",
        group=VGEO,
        frames=300,
    ),
    Scenario(
        "vgeofield-clusters",
        "VGeoField: virtual geometry clusters (--vgeo-debug clusters)",
        "Maps/VGeoField",
        ("--vgeo-debug", "clusters"),
        group=VGEO,
        frames=300,
    ),
    Scenario(
        "vgeofield-levels",
        "VGeoField: LOD levels (--vgeo-debug levels)",
        "Maps/VGeoField",
        ("--vgeo-debug", "levels"),
        group=VGEO,
    ),
    Scenario(
        "vgeofield-triangles",
        "VGeoField: triangles (--vgeo-debug triangles)",
        "Maps/VGeoField",
        ("--vgeo-debug", "triangles"),
        group=VGEO,
    ),
    Scenario(
        "vgeofield-raster",
        "VGeoField: hardware or software raster per cluster (--vgeo-debug raster)",
        "Maps/VGeoField",
        ("--vgeo-debug", "raster"),
        group=VGEO,
    ),
    Scenario(
        "vgeofield-small-pool",
        "VGeoField: 32 MiB page pool, streaming under pressure",
        "Maps/VGeoField",
        ("--page-pool", "32"),
        group=VGEO,
    ),
    Scenario(
        "vgeofield-coarse-lod",
        "VGeoField: coarse LOD (8 px threshold)",
        "Maps/VGeoField",
        ("--lod-threshold", "8"),
        group=VGEO,
    ),
    # Virtual textures (M5).
    Scenario(
        "vtgallery",
        "VTGallery: streamed 8K virtual textures (M5)",
        "Maps/VTGallery",
        group=VTEX,
        frames=60,
    ),
    Scenario(
        "vtgallery-mip",
        "VTGallery: the texture level each pixel samples (--vt-debug mip)",
        "Maps/VTGallery",
        ("--vt-debug", "mip"),
        group=VTEX,
        frames=60,
    ),
    Scenario(
        "vtgallery-residency",
        "VTGallery: residency, how far below the wanted level (--vt-debug residency)",
        "Maps/VTGallery",
        ("--vt-debug", "residency"),
        group=VTEX,
    ),
    Scenario(
        "vtgallery-small-cache",
        "VTGallery: 16 MiB tile cache, streaming under pressure",
        "Maps/VTGallery",
        ("--vt-cache", "16", "--vt-debug", "residency"),
        group=VTEX,
    ),
    # Instances and culling (M2, M4.4).
    Scenario(
        "instances100k",
        "100,000 GPU-culled instances (M2)",
        "Maps/Instances100k",
        group=INSTANCES,
        frames=300,
    ),
    Scenario(
        "instances100k-forward",
        "100,000 instances, forward path (--scene-path forward)",
        "Maps/Instances100k",
        ("--scene-path", "forward"),
        group=INSTANCES,
    ),
    Scenario(
        "instances100k-no-occlusion",
        "100,000 instances without HZB occlusion (--occlusion off)",
        "Maps/Instances100k",
        ("--occlusion", "off"),
        group=INSTANCES,
    ),
    Scenario(
        "instances1m",
        "1,000,000 instances (stretch scene)",
        "Maps/Instances1M",
        group=INSTANCES,
        frames=300,
    ),
    # Assets and basics.
    Scenario(
        "importedscene",
        "ImportedScene: glTF through the asset pipeline (M3)",
        "Maps/ImportedScene",
        group=ASSETS,
        frames=120,
    ),
    Scenario(
        "meshes",
        "Meshes: imported helmet and suit, bindless material textures",
        "Maps/Meshes",
        group=ASSETS,
    ),
    Scenario("boot", "Boot map: input echo overlay (M1)", "Maps/Boot", group=ASSETS, frames=60),
)


def showcase() -> tuple[Scenario, ...]:
    """The scenarios the dashboard renders."""
    return tuple(s for s in SCENARIOS if s.frames > 0)


@dataclass(frozen=True)
class MapInfo:
    name: str  # logical name, e.g. Maps/VGeoField
    notes: str


def discover_maps(project_dir: Path) -> list[MapInfo]:
    """Every map source of a project (`Content/**/*.fmap`), by logical name, with its notes."""
    content = project_dir / "Content"
    maps: list[MapInfo] = []
    for path in sorted(content.rglob("*.fmap")):
        notes = ""
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                notes = str(data.get("notes", ""))  # pyright: ignore[reportUnknownMemberType, reportUnknownArgumentType]
        except (OSError, ValueError):
            pass
        name = path.relative_to(content).with_suffix("").as_posix()
        maps.append(MapInfo(name, notes))
    return maps
