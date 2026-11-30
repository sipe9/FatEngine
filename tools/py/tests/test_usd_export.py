"""fetools.usd_export: USD stages built in code → the interchange `fe.usd` imports."""

import json
import math
from pathlib import Path

import pytest

from fetools import usd_export

pytest.importorskip("pxr")

from pxr import Gf, Sdf, Usd, UsdGeom, UsdShade, Vt


def _quad_stage(path: Path, *, z_up: bool, meters: float, left: bool = False) -> None:
    stage = Usd.Stage.CreateNew(str(path))
    UsdGeom.SetStageUpAxis(stage, UsdGeom.Tokens.z if z_up else UsdGeom.Tokens.y)
    UsdGeom.SetStageMetersPerUnit(stage, meters)
    root = UsdGeom.Xform.Define(stage, "/Root")
    root.AddTranslateOp().Set(Gf.Vec3d(0, 0, 100) if z_up else Gf.Vec3d(0, 100, 0))
    mesh = UsdGeom.Mesh.Define(stage, "/Root/Quad")
    # A unit-100 quad in the source ground plane (XY for Z up, XZ for Y up), facing up.
    if z_up:
        points = [(0, 0, 0), (100, 0, 0), (100, 100, 0), (0, 100, 0)]
        normal = (0, 0, 1)
    else:
        points = [(0, 0, 0), (0, 0, -100), (100, 0, -100), (100, 0, 0)]
        normal = (0, 1, 0)
    order = [0, 1, 2, 3]
    if left:
        order = [3, 2, 1, 0]
        mesh.CreateOrientationAttr(UsdGeom.Tokens.leftHanded)
    mesh.CreatePointsAttr([Gf.Vec3f(*points[i]) for i in range(4)])
    mesh.CreateFaceVertexCountsAttr([4])
    mesh.CreateFaceVertexIndicesAttr(order)
    mesh.CreateNormalsAttr([Gf.Vec3f(*normal)] * 4)
    mesh.SetNormalsInterpolation(UsdGeom.Tokens.vertex)
    st = UsdGeom.PrimvarsAPI(mesh).CreatePrimvar(
        "st", Sdf.ValueTypeNames.TexCoord2fArray, UsdGeom.Tokens.faceVarying
    )
    st.Set(Vt.Vec2fArray([Gf.Vec2f(0, 0), Gf.Vec2f(1, 0), Gf.Vec2f(1, 1), Gf.Vec2f(0, 1)]))

    material = UsdShade.Material.Define(stage, "/Looks/Red")
    shader = UsdShade.Shader.Define(stage, "/Looks/Red/Surface")
    shader.CreateIdAttr("UsdPreviewSurface")
    shader.CreateInput("diffuseColor", Sdf.ValueTypeNames.Color3f).Set(Gf.Vec3f(1, 0, 0))
    shader.CreateInput("roughness", Sdf.ValueTypeNames.Float).Set(0.25)
    shader.CreateInput("metallic", Sdf.ValueTypeNames.Float).Set(1.0)
    texture = UsdShade.Shader.Define(stage, "/Looks/Red/Normal")
    texture.CreateIdAttr("UsdUVTexture")
    texture.CreateInput("file", Sdf.ValueTypeNames.Asset).Set("textures/quad_normal.png")
    out = texture.CreateOutput("rgb", Sdf.ValueTypeNames.Float3)
    shader.CreateInput("normal", Sdf.ValueTypeNames.Normal3f).ConnectToSource(out)
    material.CreateSurfaceOutput().ConnectToSource(shader.ConnectableAPI(), "surface")
    UsdShade.MaterialBindingAPI.Apply(mesh.GetPrim()).Bind(material)
    stage.GetRootLayer().Save()


def _world(doc: dict, node_index: int, point: list[float]) -> list[float]:
    """`point` placed by node `node_index` and its ancestors (rotation-free in these tests)."""
    p = list(point)
    i: int | None = node_index
    while i is not None:
        node = doc["nodes"][i]
        w = node["rotation"][3]
        assert math.isclose(abs(w), 1.0, abs_tol=1e-6), "tests use unrotated nodes"
        p = [p[k] * node["scale"][k] + node["translation"][k] for k in range(3)]
        i = node["parent"]
    return p


def test_z_up_centimetres_become_y_up_metres(tmp_path: Path) -> None:
    src = tmp_path / "quad.usda"
    _quad_stage(src, z_up=True, meters=0.01)
    doc = usd_export.export(src)
    assert doc["format"] == usd_export.FORMAT
    assert doc["source_up_axis"] == "Z"
    assert [n["name"] for n in doc["nodes"]] == ["Root", "Quad"]
    quad = doc["nodes"][1]
    assert quad["parent"] == 0
    mesh = doc["meshes"][quad["mesh"]]
    # Source +Z (up) → +Y, source +Y → -Z; centimetres → metres.
    world = [_world(doc, 1, p) for p in mesh["points"]]
    expected = [[0, 1, 0], [1, 1, 0], [1, 1, -1], [0, 1, -1]]
    for got, want in zip(world, expected, strict=True):
        assert all(math.isclose(a, b, abs_tol=1e-5) for a, b in zip(got, want, strict=True))
    assert all(math.isclose(n[1], 1.0, abs_tol=1e-6) for n in mesh["normals"])
    assert mesh["face_counts"] == [4]
    assert mesh["uvs"] == [[0, 0], [1, 0], [1, 1], [0, 1]]
    assert mesh["face_materials"] == [0]
    red = doc["materials"][0]
    assert red["name"] == "Red"
    assert red["base_color"] == [1.0, 0.0, 0.0]
    assert red["roughness"] == 0.25
    assert red["metallic"] == 1.0
    assert red["textures"]["normal"].replace("\\", "/").endswith("textures/quad_normal.png")
    assert any(Path(p).name == "quad.usda" for p in doc["layers"])


def test_left_handed_meshes_are_rewound(tmp_path: Path) -> None:
    right, left = tmp_path / "right.usda", tmp_path / "left.usda"
    _quad_stage(right, z_up=False, meters=1.0)
    _quad_stage(left, z_up=False, meters=1.0, left=True)
    a = usd_export.export(right)["meshes"][0]
    b = usd_export.export(left)["meshes"][0]
    assert a["face_indices"] == [0, 1, 2, 3]
    # Authored 3,2,1,0 with left-handed winding: the same right-handed face, rotated.
    assert b["face_indices"] == [0, 1, 2, 3]
    assert b["uvs"] == list(reversed([[0, 0], [1, 0], [1, 1], [0, 1]]))


def test_geom_subsets_bind_faces(tmp_path: Path) -> None:
    src = tmp_path / "two.usda"
    stage = Usd.Stage.CreateNew(str(src))
    mesh = UsdGeom.Mesh.Define(stage, "/Two")
    corners = [(0, 0), (1, 0), (1, -1), (0, -1), (2, 0), (2, -1)]
    mesh.CreatePointsAttr([Gf.Vec3f(x, 0, z) for x, z in corners])
    mesh.CreateFaceVertexCountsAttr([4, 4])
    mesh.CreateFaceVertexIndicesAttr([0, 1, 2, 3, 1, 4, 5, 2])
    looks = [UsdShade.Material.Define(stage, f"/Looks/{n}") for n in ("A", "B")]
    binding = UsdShade.MaterialBindingAPI.Apply(mesh.GetPrim())
    binding.Bind(looks[0])
    subset = binding.CreateMaterialBindSubset("right", [1])
    UsdShade.MaterialBindingAPI.Apply(subset.GetPrim()).Bind(looks[1])
    stage.GetRootLayer().Save()
    doc = usd_export.export(src)
    assert [m["name"] for m in doc["materials"]] == ["A", "B"]
    assert doc["meshes"][0]["face_materials"] == [0, 1]
    assert doc["meshes"][0]["normals"] is None


def test_cli_writes_json_and_rejects_garbage(tmp_path: Path) -> None:
    src = tmp_path / "quad.usda"
    _quad_stage(src, z_up=False, meters=1.0)
    out = tmp_path / "out.json"
    assert usd_export.main([str(src), str(out)]) == 0
    assert json.loads(out.read_text(encoding="utf-8"))["version"] == usd_export.VERSION
    bad = tmp_path / "bad.usda"
    bad.write_text("#usda 1.0\n( this is not usd", encoding="utf-8")
    assert usd_export.main([str(bad), str(out)]) == 1
    assert usd_export.main([]) == 1
