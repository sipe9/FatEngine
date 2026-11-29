# Source art

DCC source files for SampleGame content, in Git LFS (D-012). Nothing here is cooked directly:
`fe import` converts a source into intermediate assets under `Content/` and records how in a
`.fimport` file next to them, so `fe import reimport` picks up changes made here.

| Source | Imported as | Contents |
| --- | --- | --- |
| `Helmet/HelmetMeshTriCentered.obj` | `Content/Imported/Helmet` | 23k triangles, 4 material slots, 4096² color / normal / roughness / AO maps |
| `Suit/suit.obj` | `Content/Imported/Suit` | 3.9k triangles, 1 material slot, 2048² albedo / normal / roughness / AO / specular maps; the cavity maps are not used yet |

Both were imported with the default settings (Y up, scale 1). To change them, reimport with
options; GUIDs and edited materials are kept:

```
fe import projects/SampleGame/SourceArt/Helmet/HelmetMeshTriCentered.obj --as Imported/Helmet --scale 0.03
```
