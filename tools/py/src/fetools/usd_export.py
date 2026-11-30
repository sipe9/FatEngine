"""USD → FatEngine import interchange (asset-pipeline.md: import, M3.9).

`python -m fetools.usd_export SOURCE OUT.json` opens a USD stage (`.usd`, `.usda`, `.usdc`,
`.usdz`) with Pixar's `usd-core` and writes what the `fe.usd` importer (tools/import) needs as
JSON. The Rust importer runs this, so `fe-import` imports USD like every other format and its
import records and reimport stay the same.

The interchange is already normalized, which keeps the Rust side small:

- **Space:** right-handed, Y up, metres, +Z front (the glTF convention). A Z-up stage is
  turned by -90° about X and `metersPerUnit` applied, to geometry and to every local
  transform (`C⁻¹·L·C`), so the hierarchy and the geometry agree.
- **Geometry:** polygons with counts and point indices; normals and texture coordinates are
  expanded to one value per face corner whatever their interpolation; left-handed meshes are
  rewound. Texture coordinates are USD's (origin bottom left).
- **Materials:** `UsdPreviewSurface` inputs (values, and `UsdUVTexture` files for connected
  inputs); a `GeomSubset` binding gives faces their own material.
- **Nodes:** every transformable prim, instance proxies included (instanced meshes are
  shared by prototype).
- **Inputs:** every layer and asset the stage depends on, so the import record hashes them.

Exit code 2 means `usd-core` is missing (`uv sync` installs it, the `usd` dependency group).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

try:
    from pxr import Gf, Usd, UsdGeom, UsdShade, UsdUtils
except ImportError:  # usd-core is optional; main() reports it
    HAVE_PXR = False
else:
    HAVE_PXR = True

FORMAT = "fe.usd-interchange"
VERSION = 1

MISSING = (
    "USD import needs Pixar's usd-core package: run `uv sync` in tools/py "
    "(the `usd` dependency group)"
)

# UsdPreviewSurface input → interchange texture slot (tools/import TextureSlot names).
_SLOTS = {
    "diffuseColor": "base_color",
    "roughness": "roughness",
    "metallic": "metallic",
    "emissiveColor": "emissive",
    "normal": "normal",
    "occlusion": "occlusion",
}


def _value(attr: Any, time: Any) -> Any:
    """An attribute's value at `time`, else its earliest sample, else None."""
    if not attr or not attr.HasValue():
        return None
    value = attr.Get(time)
    if value is None and attr.GetNumTimeSamples() > 0:
        value = attr.Get(Usd.TimeCode.EarliestTime())
    return value


def _per_corner(
    values: list[Any], interpolation: str, counts: list[int], indices: list[int]
) -> list[Any] | None:
    """Expands a primvar's flattened values to one per face corner, or None if it does not fit."""
    corners = len(indices)
    if interpolation == "constant" and values:
        return [values[0]] * corners
    if interpolation == "uniform" and len(values) >= len(counts):
        out: list[Any] = []
        for face, count in enumerate(counts):
            out.extend([values[face]] * count)
        return out
    if interpolation in ("vertex", "varying") and indices and len(values) > max(indices):
        return [values[i] for i in indices]
    if interpolation == "faceVarying" and len(values) == corners:
        return list(values)
    return None


class _Exporter:
    def __init__(self, source: Path) -> None:
        self.source = source
        self.stage = Usd.Stage.Open(str(source))
        if self.stage is None:
            raise ValueError(f"{source}: not a USD stage")
        self.time = Usd.TimeCode.Default()
        up = UsdGeom.GetStageUpAxis(self.stage)
        meters = float(UsdGeom.GetStageMetersPerUnit(self.stage)) or 1.0
        # Row vectors (Gf): p' = p · C.
        turn = Gf.Matrix4d(1.0)
        if up == UsdGeom.Tokens.z:
            turn = Gf.Matrix4d(1, 0, 0, 0, 0, 0, -1, 0, 0, 1, 0, 0, 0, 0, 0, 1)
        self.rotate = turn
        self.convert = turn * Gf.Matrix4d(1.0).SetScale(meters)
        self.convert_inv = self.convert.GetInverse()
        self.up = str(up)
        self.meters = meters
        self.warnings: list[str] = []
        self.materials: list[dict[str, Any]] = []
        self.material_of: dict[str, int] = {}
        self.meshes: list[dict[str, Any]] = []
        self.mesh_of: dict[str, int] = {}
        self.nodes: list[dict[str, Any]] = []
        self.textures_missing: set[str] = set()

    # -- materials ------------------------------------------------------------------------

    def _texture(self, shader: Any) -> str | None:
        file_input = shader.GetInput("file")
        if not file_input:
            return None
        asset = file_input.Get(self.time)
        if asset is None:
            return None
        path = asset.resolvedPath or asset.path
        if "[" in path:
            # Inside a .usdz package: not readable as a file.
            if asset.path not in self.textures_missing:
                self.textures_missing.add(asset.path)
                self.warnings.append(
                    f"texture '{asset.path}' is packaged inside the .usdz; extract it next to "
                    "the file to import it"
                )
            return None
        return path or None

    def material(self, material: Any) -> int | None:
        if not material:
            return None
        key = str(material.GetPath())
        if key in self.material_of:
            return self.material_of[key]
        entry: dict[str, Any] = {"name": material.GetPrim().GetName(), "textures": {}}
        surface = material.ComputeSurfaceSource()
        shader = surface[0] if isinstance(surface, tuple) else surface
        if shader and shader.GetIdAttr().Get() == "UsdPreviewSurface":
            for name in (
                "diffuseColor",
                "emissiveColor",
                "metallic",
                "roughness",
                "opacity",
                "opacityThreshold",
            ):
                shader_input = shader.GetInput(name)
                if not shader_input:
                    continue
                sources = shader_input.GetConnectedSources()[0]
                if sources and name in _SLOTS:
                    source_shader = UsdShade.Shader(sources[0].source.GetPrim())
                    if source_shader and source_shader.GetIdAttr().Get() == "UsdUVTexture":
                        path = self._texture(source_shader)
                        if path:
                            entry["textures"][_SLOTS[name]] = path
                    continue
                value = shader_input.Get(self.time)
                if value is None:
                    continue
                if name == "diffuseColor":
                    entry["base_color"] = [float(c) for c in value]
                elif name == "emissiveColor":
                    entry["emissive"] = [float(c) for c in value]
                else:
                    entry[name] = float(value)
            for name in ("normal", "occlusion"):
                shader_input = shader.GetInput(name)
                if not shader_input:
                    continue
                sources = shader_input.GetConnectedSources()[0]
                if sources:
                    source_shader = UsdShade.Shader(sources[0].source.GetPrim())
                    if source_shader and source_shader.GetIdAttr().Get() == "UsdUVTexture":
                        path = self._texture(source_shader)
                        if path:
                            entry["textures"][_SLOTS[name]] = path
        elif shader:
            self.warnings.append(
                f"material '{key}': shader '{shader.GetIdAttr().Get()}' is not "
                "UsdPreviewSurface; imported as a neutral material"
            )
        self.material_of[key] = len(self.materials)
        self.materials.append(entry)
        return self.material_of[key]

    def bound(self, prim: Any) -> int | None:
        material, _ = UsdShade.MaterialBindingAPI(prim).ComputeBoundMaterial()
        return self.material(material)

    # -- meshes ---------------------------------------------------------------------------

    def mesh(self, prim: Any) -> int | None:
        key = str(prim.GetPrimInPrototype().GetPath() if prim.IsInstanceProxy() else prim.GetPath())
        if key in self.mesh_of:
            return self.mesh_of[key]
        mesh = UsdGeom.Mesh(prim)
        points = _value(mesh.GetPointsAttr(), self.time)
        counts = _value(mesh.GetFaceVertexCountsAttr(), self.time)
        indices = _value(mesh.GetFaceVertexIndicesAttr(), self.time)
        if not points or not counts or not indices:
            self.warnings.append(f"mesh '{key}' has no polygons; skipped")
            return None
        counts = [int(c) for c in counts]
        indices = [int(i) for i in indices]
        if sum(counts) != len(indices) or max(indices) >= len(points) or min(indices) < 0:
            self.warnings.append(f"mesh '{key}' has inconsistent topology; skipped")
            return None
        if (_value(mesh.GetSubdivisionSchemeAttr(), self.time) or "none") != "none":
            self.warnings.append(
                f"mesh '{key}' is a subdivision surface; its control cage is imported"
            )
        rotate3 = self.rotate.ExtractRotationMatrix()
        positions = [list(self.convert.Transform(p)) for p in points]
        primvars = UsdGeom.PrimvarsAPI(prim)

        normals = None
        normal_pv = primvars.GetPrimvar("normals")
        if normal_pv and normal_pv.HasValue():
            normals = _per_corner(
                list(normal_pv.ComputeFlattened(self.time) or []),
                normal_pv.GetInterpolation(),
                counts,
                indices,
            )
        elif mesh.GetNormalsAttr().HasValue():
            normals = _per_corner(
                list(_value(mesh.GetNormalsAttr(), self.time) or []),
                mesh.GetNormalsInterpolation(),
                counts,
                indices,
            )
        if normals is not None:
            normals = [[float(c) for c in (Gf.Vec3d(n) * rotate3)] for n in normals]

        uvs = None
        uv_pv = primvars.GetPrimvar("st")
        if not (uv_pv and uv_pv.HasValue()):
            uv_pv = next(
                (
                    p
                    for p in primvars.GetPrimvarsWithValues()
                    if str(p.GetTypeName()).startswith("texCoord2")
                ),
                None,
            )
        if uv_pv:
            uvs = _per_corner(
                list(uv_pv.ComputeFlattened(self.time) or []),
                uv_pv.GetInterpolation(),
                counts,
                indices,
            )
            if uvs is not None:
                uvs = [[float(t[0]), float(t[1])] for t in uvs]

        if (_value(mesh.GetOrientationAttr(), self.time) or "rightHanded") == "leftHanded":
            # Reverse each face's corners (and their per-corner values).
            order: list[int] = []
            start = 0
            for count in counts:
                order.extend(range(start + count - 1, start - 1, -1))
                start += count
            indices = [indices[i] for i in order]
            normals = None if normals is None else [normals[i] for i in order]
            uvs = None if uvs is None else [uvs[i] for i in order]

        bound = self.bound(prim)
        face_materials = [bound if bound is not None else -1] * len(counts)
        for subset in UsdShade.MaterialBindingAPI(prim).GetMaterialBindSubsets():
            material = self.bound(subset.GetPrim())
            faces = _value(subset.GetIndicesAttr(), self.time) or []
            for face in faces:
                if 0 <= int(face) < len(counts):
                    face_materials[int(face)] = material if material is not None else -1

        self.mesh_of[key] = len(self.meshes)
        self.meshes.append(
            {
                "name": prim.GetName(),
                "points": positions,
                "face_counts": counts,
                "face_indices": indices,
                "normals": normals,
                "uvs": uvs,
                "face_materials": face_materials,
                "double_sided": bool(_value(mesh.GetDoubleSidedAttr(), self.time)),
            }
        )
        return self.mesh_of[key]

    # -- hierarchy ------------------------------------------------------------------------

    def walk(self) -> None:
        parents: dict[str, int | None] = {}
        prims = iter(Usd.PrimRange(self.stage.GetPseudoRoot(), Usd.TraverseInstanceProxies()))
        for prim in prims:
            if prim.IsPseudoRoot():
                continue
            parent_path = str(prim.GetParent().GetPath())
            parent = parents.get(parent_path)
            path = str(prim.GetPath())
            if not prim.IsA(UsdGeom.Imageable) or not prim.IsActive():
                prims.PruneChildren()
                continue
            if UsdGeom.Imageable(prim).ComputeVisibility(self.time) == UsdGeom.Tokens.invisible:
                prims.PruneChildren()
                continue
            if not prim.IsA(UsdGeom.Xformable):
                parents[path] = parent
                continue
            local = UsdGeom.Xformable(prim).GetLocalTransformation(self.time)
            converted = self.convert_inv * local * self.convert
            transform = Gf.Transform(converted)
            quat = transform.GetRotation().GetQuat()
            imag = quat.GetImaginary()
            mesh = self.mesh(prim) if prim.IsA(UsdGeom.Mesh) else None
            parents[path] = len(self.nodes)
            self.nodes.append(
                {
                    "name": prim.GetName(),
                    "parent": parent,
                    "translation": [float(c) for c in transform.GetTranslation()],
                    "rotation": [
                        float(imag[0]),
                        float(imag[1]),
                        float(imag[2]),
                        float(quat.GetReal()),
                    ],
                    "scale": [float(c) for c in transform.GetScale()],
                    "mesh": mesh,
                }
            )

    def dependencies(self) -> list[str]:
        try:
            layers, assets, _unresolved = UsdUtils.ComputeAllDependencies(str(self.source))
        except Exception:
            return [str(self.source)]
        paths = [layer.realPath for layer in layers if layer.realPath]
        paths.extend(str(a) for a in assets)
        return sorted({p for p in paths if p and "[" not in p})

    def document(self) -> dict[str, Any]:
        self.walk()
        return {
            "format": FORMAT,
            "version": VERSION,
            "source_up_axis": self.up,
            "source_meters_per_unit": self.meters,
            "layers": self.dependencies(),
            "materials": self.materials,
            "meshes": self.meshes,
            "nodes": self.nodes,
            "warnings": self.warnings,
        }


def export(source: Path) -> dict[str, Any]:
    """The interchange document for the stage at `source`."""
    return _Exporter(source).document()


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print("usage: python -m fetools.usd_export SOURCE OUT.json", file=sys.stderr)
        return 1
    if not HAVE_PXR:
        print(MISSING, file=sys.stderr)
        return 2
    source, out = Path(argv[0]), Path(argv[1])
    try:
        doc = export(source)
    except Exception as e:  # pxr raises Tf errors as plain exceptions
        print(f"{source}: {e}", file=sys.stderr)
        return 1
    out.write_text(json.dumps(doc, separators=(",", ":")), encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
