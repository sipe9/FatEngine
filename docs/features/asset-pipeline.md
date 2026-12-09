# Asset Pipeline (Import → Intermediate → Cook)

| | |
|---|---|
| **Status** | In progress: incremental/parallel cooking and local DDC (M1–M2), asset model and registry (M3.1), importers (M3.2), mesh/texture/material/scene processors (M3.3), shared DDC, process executor, validation and fuzzing (M3.8), FBX and USD importers and hot reload into a running game (M3.9) |
| **Milestone** | M3 (v1), extended by every content feature |
| **Crates** | `fe_import`, `fe_cook`, `fe_ddc`, `fe_asset` (shared asset model), `fe_py` (scripting) |
| **Depends on** | [Core](core.md) (reflection/serialization), [Python tooling](python-tooling.md) |
| **Used by** | [Editor](editor.md), [Runtime I/O](runtime-io-and-packaging.md), every content type |
| **Tests** | [TESTING.md → Asset pipeline](../TESTING.md#asset-pipeline) |

## Goals
- Keep three clearly separated data states:
  1. **Source**: DCC files (`.blend`, `.fbx`, `.gltf/.glb`, `.usd`, `.psd`, `.png`, `.exr`, `.wav`, …).
  2. **Intermediate**: engine-owned assets that the editor reads and writes. They are diffable and mergeable, and refer to each other by GUID (D-008).
  3. **Cooked**: platform-specific binary data, optimized for loading and streaming.
- **Incremental and deterministic** cooking. The same inputs always produce byte-identical output.
- A content-addressed **Derived Data Cache (DDC)** shared by the team and CI, so nobody processes the same asset twice.
- A designer-friendly workflow: hot reload of cooked changes into a running game or editor, clear errors, and validation rules.

## Design

### Asset model
- Every asset has a **GUID**, a **type**, **metadata** (text, reflection-serialized) and optional **bulk data** (binary sidecars, content-hashed).
- Example layout on disk:
  ```
  Content/Props/Rock01.fmesh          # text: GUID, import settings, material slots, refs
  Content/Props/Rock01.fmesh.bulk     # binary: imported vertex/index data (content hash in meta)
  Content/Props/Rock01.fimport        # import record: source path, settings, input hashes, GUIDs
  ```
- References are `AssetRef<T>(GUID)`. Paths exist only for display and organization, so renaming or moving an asset never breaks a reference.
- **Asset registry:** an index of GUID → path, type, dependencies and tags. It is rebuilt incrementally by a file watcher and queried by the editor and the cooker.
- **Redirectors** are not needed, because references never use paths.

### Implemented (M3.1: asset model and registry)
- **`fe_asset::AssetRef<T>`:** a typed reference by GUID. It serializes as the bare GUID string in intermediate JSON and as 16 bytes in cooked data, and rejects the nil GUID.
- **Common header:** every intermediate file is a JSON object with `format`, `schema_version` and `guid`. Bulk sidecars are listed under `bulk` as `{file, hash}` (BLAKE3), with files relative to the intermediate.
- **`fe_cook::registry::Registry`:** every intermediate asset of the project's `Content/` and the `Engine/` mount, indexed by GUID. Each entry has the asset's kind (`format`), logical name, path, content hash, references and sidecars.
  - **References are found generically:** any hyphenated GUID string in the file, other than its own `guid`. This works for every asset type without knowing its schema.
  - **Incremental:** `refresh()` re-reads only files whose size or modification time changed. It reports assets added, removed, moved (same GUID, new path) and modified.
  - **Problems** are collected, not thrown: duplicate or nil GUIDs, unreadable headers, references to unknown GUIDs, and missing or mismatched sidecars, including Git LFS pointers.
- **The cooker uses the registry:**
  - Duplicate or nil GUIDs fail a cook before anything is written.
  - Processors resolve `AssetRef`s with `CookContext::resolve(guid)`, and the GUID → name map travels in each `CookJob`, so it works on any executor.
  - `CookContext::read_bulk` reads a sidecar as a tracked dependency and checks its recorded hash.
  - Renaming or moving a referenced asset recooks its referrers under the new name. A test found the planner reusing a stale dependency name; fixed.
- **Tools:**
  - `fe-cook registry [--json]` and `fe assets [--json]` list assets, references and problems.
  - `fe lint` (part of `fe ci`) fails on any registry problem.

### Implemented (M3.2: importers)
- **`fe_import`** (tool crate, never in packaged builds) has an `Importer` trait and three importers:
  - **OBJ + MTL**, a parser of our own:
    - Polygons are fan-triangulated, `v/vt/vn` corners are welded, and negative indices and `v x y z r g b` colors are supported.
    - There is one submesh per `usemtl`, and `v` is flipped.
  - **glTF 2.0** (`.gltf` with external or data-URI buffers, `.glb`) via the `gltf` crate (parsing only):
    - Meshes, triangle primitives as submeshes, metallic-roughness materials and textures, and the default scene's node hierarchy.
    - Skins and animations are skipped with a warning.
  - **Images** (PNG, JPEG, TGA) via the `image` crate (headers only; decoding comes with the texture processor, M3.3).
- **Intermediate formats** (`fe_cook::imported`, canonical JSON, checked by `fe-cook format` and the registry):
  - `.fmesh` plus a `.bulk` sidecar: tightly packed attribute streams and `u32` indices, 16-byte aligned, plus submeshes with material `AssetRef`s and bounds.
  - `.fmat`: metallic-roughness factors and texture slots `base_color`, `normal`, `metallic_roughness`, `roughness`, `metallic`, `occlusion`, `emissive`, `specular` and `height`.
  - `.fmi` (D-031, [materials.md](materials.md)): a material instance, the `parent` material and optional overrides (base color, metallic, roughness, emissive, and texture slots, `null` removing the parent's). Written by the editor, not by importers.
  - `.ftex`: image info and cook settings (usage, sRGB, mips, normal green direction). The **source image itself** is the sidecar (`*.ftex.png`).
  - `.fscene`: nodes with a parent, TRS transform and optional mesh reference.
- **Conventions (D-016):** importers convert into right-handed, Y up, metres, −Z forward, counter-clockwise, with texture coordinates from the top left.
  - Settings name the source's `up` and `forward` axes and its `scale` (metres per unit).
  - The conversion is always a proper rotation, so winding never flips. Node transforms are conjugated, so the hierarchy converts consistently.
  - Defaults: OBJ is Y up, −Z forward. glTF is Y up and +Z forward (its assets face +Z, so they turn to face −Z).
- **Texture binding:**
  1. Explicit settings (`--texture [MATERIAL:]SLOT=FILE`).
  2. The source file (MTL `map_*`, `norm`, `bump`; glTF material textures).
  3. **Discovery by file name** for slots still empty (OBJ default, off for glTF). The last `_` part names the role, e.g. `rock_albedo.png` or `rock_normal.png`.
     - A file named after a material applies to that material only.
     - Among alternatives, `albedo` beats `basecolor`, which beats `color`, which beats `diffuse`, with a warning.
     - Variants such as `_normal_flipped` are never guessed.
  - The report notes the images nobody uses.
  - MTL factors whose texture is bound are set to 1, because MTL files often carry a placeholder `Kd 0.8`.
- **Import record** (`<name>.fimport`) holds:
  - the source path, relative to the record (absolute if the two share nothing above the drive root);
  - the importer and its version;
  - the settings;
  - every input file's hash;
  - every written asset's GUID and files, keyed by a source name (`mesh/…`, `material/<slot>`, `texture/…`, `scene`).
- **Reimport:**
  - It keeps the GUIDs and the settings (command-line options change the stored ones), texture settings, and **existing material files**: materials are the user's after the first import, and `--reset-materials` rewrites them.
  - Slots are remapped by name; assets the source no longer has are deleted.
  - An import never overwrites a file it does not own.
  - Output is deterministic: the same inputs and record give byte-identical files, and unchanged files are not rewritten.
- **Tools:**
  - `fe import SOURCE --as NAME [--up/--forward/--scale/--normals/--texture/--virtual-geometry/--reset-materials/--dry-run]` (`--virtual-geometry on` since M4.1: see [virtual-geometry.md](virtual-geometry.md#implemented-m41-cooked-virtual-geometry));
  - `fe import reimport [NAME…] [--force]`, which reimports records whose inputs or importer changed;
  - `fe import list`.
- FBX and USD followed in M3.9 (below). Glob-style discovery rules per project could follow if naming conventions vary.

### Implemented (M3.3: processors)
Imported content now cooks into runtime formats (`fe_asset::{mesh, material, texture, scene}`), read by the same decoders in editor and packaged builds. Every processor is deterministic: serial and parallel cooks, incremental and clean cooks, and cooks on different machines give the same bytes.
- **Texture** (`.ftex` + image → `.ctex`, `fe_cook::texture_cook`):
  - Decodes the image (8 or 16 bits per channel) to linear float; sRGB color is decoded first.
  - Mips are a full chain to 1×1 (unless `mips: false`): a 2×2 box filter **in linear light** (a black/white checkerboard mips to sRGB 188, not 128). Normal maps are averaged as vectors and renormalized, and `normal_green: down` maps are flipped to green-up.
  - Formats: color → BC7 (`_SRGB` when `srgb`); normal → BC5 (Z reconstructed in the shader); linear gray (R = G = B, alpha ignored, since no linear slot reads it) → BC4; other linear → BC7. A mip 0 that is not a multiple of 4 is stored as RGBA8.
  - Encoder: `texture-compressor`, scalar build (D-026); BC7 Quality, BC4/BC5 Balanced.
  - **Normal maps** (M6.2, D-027) also carry a roughness companion: a BC4 chain from level 1 holding the GGX roughness the spread of each texel's level-0 normals is worth, for specular antialiasing ([lighting-and-shadows.md](lighting-and-shadows.md#implemented-m62-specular-antialiasing-from-normal-maps)).
  - `virtual_texture: true` (M5.1) cooks a virtual texture: tiles with borders in a tile section, the mip tail resident ([virtual-texturing.md](virtual-texturing.md#implemented-m51-cooked-virtual-textures)). Square powers of two of at least 256 texels only.
  - **DDC:** the cooked payload is cached under a key of processor and format versions, encoder identity (`texture_cook::ENCODER`), image hash, container and settings. A cook with no reusable cook DB (new output directory, CI, another branch) gets every unchanged texture from the DDC. On SampleGame (9 textures, 2K–4K): 4.75 s cold, 0.2 s warm for the whole project.
- **Mesh** (`.fmesh` + bulk → `.cmesh`, `fe_cook::mesh_cook`):
  - Checks that streams are finite, renormalizes normals and rejects zero normals with the vertex index.
  - **Tangents:** meshes with `uv0` and no tangents (every OBJ, many glTF files) get MikkTSpace tangents (`bevy_mikktspace`). Its `acos` is supplied by `detmath` so results do not depend on the platform's math library. Vertices whose corners get different tangents (UV seams, mirrored UVs) are split.
  - 16-bit indices whenever every index fits; bounds per mesh and per submesh; every material reference must resolve.
  - **Virtual meshes** (M4, [virtual-geometry.md](virtual-geometry.md)): the cluster DAG goes into the cooked mesh, and from M4.6 (`.cmesh` v3) every page but the root pages is compressed on its own (GDeflate) into a page section after the payload, which the runtime streams page by page.
- **Material** (`.fmat` → `.cmat`): parameters and texture references by GUID, sorted by slot. Each bound texture must exist, be a texture, and have the usage its slot needs (a normal map bound as base color is an error naming the slot and texture).
- **Material instance** (`.fmi` → `.cmat`): the parent `.fmat`'s values with the overrides, cooked as a plain material, so everything that loads materials loads instances. The parent's file is a dependency (an edit recooks every instance); the instance's own texture overrides are checked like a material's. The parent must be a `.fmat`: an instance of an instance names that instance's parent and copies its overrides.
- **Scene** (`.fscene` → `.cscene`): nodes keep their local TRS and get a world matrix and world bounds (from the mesh's bounds) at cook time, plus scene bounds, so loading needs no hierarchy math.
- **Dependencies:** materials and scenes read the intermediate files of the textures and meshes they reference (tracked), so editing a referenced file recooks them; the expensive texture and mesh cooks happen once.
- **Determinism helpers (`fe_cook::detmath`):** sRGB transfer tables built by bisection and an `acos` from range reduction and a series. Both use only correctly rounded IEEE operations, because `powf`/`acos` come from the platform CRT and may differ between machines sharing a DDC.
- **Known limitations:**
  - Normal-map variance is not yet baked into roughness, and roughness mips are box-filtered rather than filtered as α². Specular antialiasing is planned with the M6 BRDF ([lighting-and-shadows.md](lighting-and-shadows.md#specular-antialiasing-normal-and-roughness-mips)).
  - A linear texture whose channels differ slightly (SampleGame's `suit_roughness`) cooks as BC7, although single-channel slots read only R. A per-texture channel setting, filled in by the importer from the slot, would make it BC4.
  - No vertex cache optimization or vertex quantization yet (the renderer decides its GPU layout in M3.4).
  - JPEG decoding determinism across CPUs is unverified.

### Import
- Importers are plugins: `Importer { extensions, import(source, settings) -> IntermediateAsset }`.
- v1 importers:
  - **glTF 2.0** (`gltf` crate): meshes, materials, textures, skins, animations.
  - **FBX** via `ufbx` bindings.
  - **Images** via the `image` crate (PNG, TGA, JPEG) and the `exr` crate (EXR). PSD is flattened.
  - **Audio**: WAV/FLAC.
- **USD:** native, with the `openusd` Rust crate (M3.9): composition, UsdGeom and UsdShade, `.usda`/`.usdc`/`.usdz`.
- Reimport keeps user-edited settings and remaps material slots by name.
- Units and axis conversion happen at import (D-016).

### Cooking
- `fe-cook` CLI, also callable as a library from the editor (cook-on-the-fly).
- **Cook graph:** asset → processor → derived outputs. Dependencies are tracked explicitly (including transitive and soft references).
- **Processors** for each asset type and target platform, for example:
  - Mesh → [virtual geometry](virtual-geometry.md) cluster DAG + streaming pages + RT proxy mesh
  - Texture → BC1/3/4/5/6H/7 encode, mip generation, [VT](virtual-texturing.md) tile split
  - Material → shader compile ([shader pipeline](shader-pipeline.md))
  - World → partitioned cells, HLOD ([world streaming](world-streaming.md))
- **DDC key** = hash(processor ID + processor version + input asset content hashes + settings + target platform). Local DDC on disk, plus a shared DDC (HTTP or S3-compatible) filled by CI.
- **Target profiles:** `win64-high`, `win64-low` and later the console profiles. Profiles control texture formats, LOD bias, quality tiers and compression.
- Output goes to the package/container format described in [runtime-io-and-packaging.md](runtime-io-and-packaging.md).

### Incremental cooking & dependency tracking (D-022)
```
 scan Content/ ──▶ for each asset (any order; dependencies are cooked first on demand):
                     old record valid?  ── all recorded deps unchanged? (file hash / dep asset key)
                          │ yes                + same processor & format version
                          ▼                    + output present with recorded hash
                     UP TO DATE (reuse key)
                          │ no
                          ▼
                     COOK via processor ── every read goes through CookContext:
                                            ctx.read_source(path)      → File dep + hash
                                            ctx.depend_on_asset(name)  → Asset dep + its key
                     key = H(processor, versions, platform, config, sorted deps)
 then: write manifest · delete outputs of removed assets and untracked files · save cook DB
```
- **Processor contract:**
  - Pure function of the inputs it reads through `CookContext`. No direct file system access, environment, time or randomness.
  - Bump `version()` when the processor's behavior changes. `format_version()` follows the cooked format version in `fe_asset`.
- **Dependency kinds:**
  - `File`: project-relative path + content hash.
  - `Asset`: logical name + key of the dependency asset. A change anywhere down the chain changes that key, so every dependent recooks transitively.
  - Later: `Setting` (project/platform settings a processor reads) and engine content.
- **Cycles** between assets are detected and reported as errors.
- **Cook DB** (`<out>.cookdb.json`): see D-022. `fe-cook cook --force` ignores it and cooks everything.
- **Report:** every cook lists the assets it **cooked**, found **up to date** and **removed**. Tests assert on this list.
- **Implemented (M2.5):** font assets. A `.ffont` (canonical JSON) names a TTF/OTF, raster size, distance-field spread and character set. `FontProcessor` bakes it into a `.cfont` (`fe_asset::font::FontAsset`): a single-channel SDF atlas from an exact Euclidean distance transform with coverage-refined edges, deterministic shelf packing and glyph metrics. The font file itself never ships.
- **Implemented (M2.3):** the local DDC tier (`fe_ddc`: content-addressed, atomic writes, integrity-checked), used for compiled shaders. Engine content is mounted into every cook as `Engine/...`, and external tools are cook dependencies (`Tool { name, version }`).
- **Later steps:** a shared DDC keyed by the cook key (M3) and an mtime/size fast path ahead of hashing for very large projects.

### Parallel and distributed cooking (D-023)
```
            plan (DAG, cycle check)                  execute (ready = all deps done)
 Content/ ───────────────────────────▶  ┌─ thread executor  (now: --jobs N)
                                        ├─ process executor (M3: fe-cook worker, crash isolation)
                                        └─ remote executor  (post-M3: fe-cook agents on the network)
                      CookJob { name, processor, platform, config, dep_keys }  ──▶  JobResult
                      inputs: CookContext → InputSource (local FS | coordinator/CAS fetch)
                      outputs: Sink (local dir | memory | shared DDC)
```
- Processors don't know which executor runs them. Adding an executor is transport work only.
- Remote agents never need a project checkout: every read goes through `InputSource` and is verified against the content hash.
- The thread executor runs the plan as a `JobGraph` on the engine job system (`fe_core::jobs`, M1.7).

### Implemented (M3.8: shared DDC, process executor, validation, fuzzing)
- **Process executor (D-023):** `fe-cook cook --processes` (`CookRequest::executor`) runs jobs in `fe-cook worker` processes, one per cook thread.
  - Jobs travel as length-prefixed frames (a JSON `CookJob` in; status, JSON record and output bytes back).
  - **Crash isolation:** a worker that dies (abort, access violation, out of memory) is replaced and the job retried once. A second crash fails the cook with `WorkerCrashed { asset }`, and the cook itself survives.
  - Output and cook DB are byte-identical to the thread executor (tested on SampleGame).
  - Test hooks `FE_COOK_WORKER_CRASH` and `FE_COOK_WORKER_CRASH_MARKER` make a worker abort on a named asset.
- **Shared DDC tier (`fe_ddc::SharedTier`):** a directory (network share) or an HTTP server (`fe-ddc serve`, `fe ddc serve`), behind the local tier.
  - **Reads:** a local miss asks the shared tier, and a verified hit is written back locally.
  - **Writes:** go to the shared tier when `FE_DDC_SHARED_WRITE=1` (CI, warming).
  - **Integrity:** entries carry their BLAKE3, so damaged shared entries are misses. The server accepts only well-formed entry paths and uploads whose digest matches, with an optional bearer token.
  - **Failures:** a failing shared tier degrades to misses; after 3 consecutive failures it is switched off for the process.
  - **Configuration:** `FE_DDC_SHARED` (`http://host:port[/prefix]` or a path) and `FE_DDC_TOKEN`. Logs never show the token. HTTP is plain, for trusted networks; `https` is refused.
  - **Measured on SampleGame:** a cold cook took 3.3 s and filled the server; a second machine with an empty local tier cooked in 0.2 s, with all 29 DDC lookups served by the shared tier.
- **CI warming:**
  - CI keeps its DDC (`FE_DDC_DIR` in the workspace) between runs with `actions/cache`. Keys are content hashes, so any older cache is safe.
  - With `FE_DDC_SHARED`/`FE_DDC_TOKEN` secrets set, CI fills the shared tier for everyone.
  - `fe ddc warm` force-cooks every configuration into scratch directories.
  - `fe-cook` prints DDC hits, shared hits, misses and errors after a cook.
- **Validation (`fe_cook::validate`, `fe-cook validate`, `fe validate`; part of `fe lint`):**
  - **Built-in rules,** configured in an optional `<project>/Validation.toml` (unknown keys are errors; `disabled` lists rule ids):
    - `references`;
    - `texture.max_size` and `texture.power_of_two`;
    - `texture.usage`: a texture bound to a slot must have that slot's usage, e.g. a normal map marked as color data;
    - `mesh.max_triangles` and `mesh.max_submeshes`;
    - `naming.portable` and `naming.prefix` (per kind);
    - `map.material_override`: a placement's material overrides name materials or material instances (D-031).
    - `material.albedo` (warning): a base colour no texture multiplies, a material's own or a layer's, outside measured ranges: a dielectric's linear luminance outside `albedo_range` (default 0.01 to 0.9, charcoal to fresh snow), a metal's below `metal_albedo_min` (default 0.3). Partly metallic values are not checked (D-031).
  - **Python project rules:** `--json` emits every asset's summary, and `fetools.validation` runs `<project>/Validation/*.py` (`check(assets) -> findings`) over it. A rule that raises is an error finding.
  - Errors fail validation; warnings are reported.
- **Fuzzing (`fe_fuzz`, `fe-fuzz`, `fe fuzz`):** mutation fuzzing on stable Rust of every reader of untrusted bytes:
  - containers, GDeflate and image headers;
  - the OBJ/MTL and glTF/GLB importers, run for real on a file holding each input;
  - intermediate files and manifests;
  - every cooked-asset decoder.
  - **Seeds** are valid samples built in code, and the mutations are deterministic per seed.
  - **Saved inputs:** crashing inputs go to `fuzz/crashes/`; once fixed they move to `fuzz/regressions/`, which every run replays. `fe-fuzz replay` shows the panic's location.
  - `cargo test -p fe_fuzz` (so `fe ci`) runs 400 mutations per target from a fixed seed.
  - **Found:** the `gltf` crate panics on two malformed files (an accessor index its validation does not bounds-check, and an image with neither a URI nor a buffer view). The glTF importer now rejects such images explicitly and turns any parser panic into an import error; both inputs are regressions.
  - Sanitizers (undefined behaviour that does not panic) need `cargo-fuzz` on a nightly Linux runner: the follow-up.

### Implemented (M3.9: FBX and USD importers, hot reload)
- **FBX (`fe.fbx`, ufbx 0.11, MIT):** binary and ASCII FBX.
  - **Space:** ufbx converts the file's own axes and `UnitScaleFactor` to right-handed, Y up, metres, +Z front (it may put the axis change on a root node), and bakes geometric transforms into helper nodes. The import settings then apply as for glTF (`up +y`, `forward +z`).
  - **Meshes:** polygons triangulated by ufbx, corners welded, one submesh per material slot, UVs flipped (FBX's origin is the bottom left); normals generated when missing.
  - **Materials:** ufbx's PBR view of whatever shading model the file used (base color, roughness, metalness, emission, opacity → blend), with base color, roughness, metallic, emissive, normal and occlusion maps.
  - **Textures:** embedded image data, or files next to the source (stored path, then file name); texture discovery fills empty slots.
  - Skins, blend shapes and animation are warned about and not imported yet.
- **USD (`fe.usd`: `.usd`, `.usda`, `.usdc`, `.usdz`):** read natively with `openusd` 0.9 (a pure Rust implementation of USD, MIT; its vendored schema code is under the Tomorrow Open Source Technology License 1.0) and `openusd-schemas` (UsdGeom, UsdShade). No Python or C++ is involved.
  - **Composition:** sublayers, references, payloads, variants, inherits and specializes as openusd composes them (it passes the AOUSD core-specification composition suite); instance proxies are traversed, and instanced meshes are shared by prototype; inactive and invisible prims are skipped.
  - **Space:** the stage's `upAxis` and `metersPerUnit` are applied to geometry and to every local transform (`C·L·C⁻¹`), giving right-handed, Y up, metres, +Z front; the import settings then apply as for glTF.
  - **Geometry:** normals and texture coordinates (`st`, else the first `texCoord2` primvar) expanded to face corners whatever their interpolation (indexed primvars flattened); left-handed meshes rewound; fan triangulation, corner welding, UV flip. Every index is checked.
  - **Materials:** the `UsdPreviewSurface` bound for the preview purpose (falling back to all purposes), with `GeomSubset` bindings giving faces their own material. Values and `UsdUVTexture` files, including textures packaged inside a `.usdz`. Opacity below 1 blends, `opacityThreshold` masks; double-sided meshes make their materials double-sided; other shaders import as neutral materials with a warning.
  - **Inputs:** every layer of the stage (sublayers, references) and every texture file is hashed into the import record, so editing a sublayer makes the import stale.
  - **History:** M3.9 first shipped a Python converter on Pixar's `usd-core`; it was replaced the same day by openusd (importer version 2, so earlier USD imports reimport).
  - Not yet: skeletons, blend shapes, animation, opacity textures.
- **Hot reload into a running game:** see runtime-io-and-packaging.md (M3.9). Editing or reimporting an asset while the game runs shows up within a fraction of a second.

### Validation
- Rules are pluggable (Rust built-ins plus Python rules): texture size/format, missing references, naming conventions, triangle/material budgets per asset type, and so on.
- They run at save time in the editor, at cook time, and in CI on every content change.

### Source control (D-012: Git + Git LFS)
- **Git (text):** asset metadata (`.fmesh`, `.ftex`, `.fmat`, …), per-entity world files, data tables. These must stay merge-friendly, with stable field ordering and one value per line where practical.
- **Git LFS (binary):** `*.bulk` sidecars, DCC sources (`.blend`, `.fbx`, `.psd`, `.exr`, …), audio sources, golden images. Non-mergeable types are `lockable`.
- Since sidecar files are content-hashed, the metadata records the hash. A mismatch (e.g. a missing `git lfs pull`) is caught by validation instead of failing at cook time.
- Tools access Git through an interface (status, lock/unlock, who-locked), so the editor and the CLI share the same behaviour.

## Work breakdown
1. ✅ Asset model, GUIDs, intermediate serialization, registry (M3.1; file-watcher driving is the editor's, M9)
2. ✅ Importer framework + OBJ/MTL, glTF and image importers (M3.2)
3. Cook graph + DDC (local) + deterministic output
4. ✅ Mesh, texture, material and scene processors (simple path before virtual geometry / VT exist; M3.3)
5. ✅ Shared DDC + CI DDC warming (M3.8)
6. ✅ Validation framework (M3.8)
7. ✅ FBX (ufbx) and USD (openusd) importers (M3.9)
8. ✅ Cook-on-the-fly + hot reload into a running game (M3.9)

## Open questions
- ~~Where are bulk sidecars stored?~~ Resolved by D-012: next to the metadata, in Git LFS.
- If the LFS repo grows too large, consider a partial clone / sparse checkout policy per role (e.g. designers skip DCC sources).
