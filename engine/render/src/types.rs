//! Structs shared with shaders (`#[derive(GpuStruct)]`). Every type here is registered in
//! [`gpu_types`], from which `fe-shader gen-types` writes
//! `engine/content/Shaders/Generated/GpuTypes.hlsl` (CI checks it is up to date).

use fe_gpu_types::{GpuStruct, GpuStructInfo, info};

/// Root constants of `Engine/Shaders/Fill`: writes `base + i * stride` (or
/// `base + i * i * stride` with `FILL_SQUARES`) for `i < count` into the raw buffer at bindless
/// descriptor `output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct FillParams {
    pub output: u32,
    pub count: u32,
    pub base: u32,
    pub stride: u32,
}

/// Root constants of `Engine/Shaders/Compose` (D-031): evaluates the compose program in the raw
/// buffer `program` (its texture slots name bindless SRVs of float textures, listed in the raw
/// buffer `textures`) at the `count` texels from `origin` of a `size` image over UV 0 to 1
/// (wrapping: texel `(origin + i) mod size`), and writes them to `dst + i` of the four RGBA
/// float UAVs. Textures are read at the mip whose texels best match the image's
/// ([`COMPOSE_ENCODE`] in `flags`: as virtual texture tiles store them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct ComposeParams {
    pub program: u32,
    pub textures: u32,
    pub base_color: u32,
    pub orm: u32,
    pub normal: u32,
    pub emissive: u32,
    pub size: [u32; 2],
    pub origin: [u32; 2],
    pub count: [u32; 2],
    pub dst: [u32; 2],
    pub flags: u32,
}

/// [`ComposeParams::flags`]: write channels as a material samples a texture: the normal's XY
/// mapped to 0 to 1 (as a normal map), the rest unchanged.
pub const COMPOSE_ENCODE: u32 = 1;
/// A compose program's texture table entry: the SRV index, read as a normal map (X and Y in
/// R and G, mapped to 0 to 1: the unit vector comes back, Z reconstructed).
pub const MAT_TEXTURE_NORMAL_MAP: u32 = 1 << 31;
/// A texture table entry read as gray: R (a one-channel BC4 texture) in R, G and B.
pub const MAT_TEXTURE_GRAY: u32 = 1 << 30;

/// Root constants of `Engine/Shaders/Test/LayoutProbe`: `count` probes into the structured
/// buffer at bindless descriptor `output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct ProbeParams {
    pub output: u32,
    pub count: u32,
}

/// Root constants of `Engine/Shaders/Test/RayQueryProbe`: a `width × height` ray grid against
/// the TLAS at descriptor `tlas`, results into the raw buffer at descriptor `output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct RayQueryParams {
    pub tlas: u32,
    pub output: u32,
    pub width: u32,
    pub height: u32,
}

/// Root constants of `Engine/Shaders/Test/Atomics64`: `count` threads contend on the raw buffer
/// at descriptor `output` (u64 max at byte 0, u32 count at byte 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct AtomicsParams {
    pub output: u32,
    pub count: u32,
}

/// One overlay quad (`Engine/Shaders/Overlay`): a solid rectangle (`kind` 0), a glyph from
/// the font's distance-field atlas (`kind` 1), an anti-aliased line (`kind` 2: the ends in
/// `rect`, half the width in `uv.x`) or a triangle (`kind` 3: corners in `rect.xy`, `rect.zw`,
/// `uv.xy`). 64 bytes so ring allocations stay aligned.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct OverlayInstance {
    /// `[x0, y0, x1, y1]` in pixels (top-left origin).
    pub rect: [f32; 4],
    /// Atlas coordinates `[u0, v0, u1, v1]` (glyphs; lines and triangles use it as above).
    pub uv: [f32; 4],
    /// Linear RGB + alpha.
    pub color: [f32; 4],
    pub kind: u32,
    pub reserved: [u32; 3],
}

/// Root constants of `Engine/Shaders/Overlay`.
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct OverlayParams {
    /// Structured buffer of `OverlayInstance`s (bindless).
    pub instances: u32,
    /// Index of this draw's first instance in that buffer.
    pub first: u32,
    /// Font atlas texture (bindless) and its sampler.
    pub atlas: u32,
    pub sampler: u32,
    /// Render target size in pixels.
    pub viewport: [f32; 2],
    /// HDR targets (M6.8): colours are written linear times this (paper white in scRGB);
    /// 0: sRGB-encoded (SDR). y unused.
    pub linear_scale: f32,
    pub reserved: f32,
}

/// Instance flag: the slot holds a live instance (zeroed slots are empty).
pub const INSTANCE_ALIVE: u32 = 1;
/// Instance flag: selected in a tool (the editor's viewports outline it, `Engine/Shaders/Select`).
pub const INSTANCE_SELECTED: u32 = 2;
/// Instance flag: under the cursor in a tool (outlined more faintly than selected ones).
pub const INSTANCE_HOVERED: u32 = 4;

/// One instance of the GPU scene (`Engine/Shaders/Scene`), 96 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct GpuInstance {
    /// World transform, row-major 3×4 (`mul(transform, float4(p, 1))`).
    pub transform: [[f32; 4]; 3],
    /// Linear RGB, alpha unused.
    pub color: [f32; 4],
    /// World-space bounding sphere `[x, y, z, radius]`.
    pub bounds: [f32; 4],
    pub mesh: u32,
    /// [`INSTANCE_ALIVE`], [`INSTANCE_SELECTED`], [`INSTANCE_HOVERED`].
    pub flags: u32,
    /// The instance's material remap (D-031: a placement's overrides): its first pair in the
    /// material table's remap region, and how many (0: its mesh's own materials).
    pub materials: u32,
    pub material_count: u32,
}

/// A scatter-upload item: write `instance` fields into slot `index` (112 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct InstanceUpdate {
    pub index: u32,
    pub reserved: [u32; 3],
    pub transform: [[f32; 4]; 3],
    pub color: [f32; 4],
    pub bounds: [f32; 4],
    pub mesh: u32,
    pub flags: u32,
    pub materials: u32,
    pub material_count: u32,
}

impl InstanceUpdate {
    pub fn new(index: u32, instance: &GpuInstance) -> InstanceUpdate {
        InstanceUpdate {
            index,
            reserved: [0; 3],
            transform: instance.transform,
            color: instance.color,
            bounds: instance.bounds,
            mesh: instance.mesh,
            flags: instance.flags,
            materials: instance.materials,
            material_count: instance.material_count,
        }
    }
}

/// A mesh: its range of [`GpuDraw`]s (one per submesh) and of [`GpuChunk`]s (the visibility
/// buffer path).
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct GpuMesh {
    pub first_draw: u32,
    pub draw_count: u32,
    pub first_chunk: u32,
    pub chunk_count: u32,
    /// Virtual geometry clusters (`GpuVCluster`); none for regular meshes.
    pub first_vcluster: u32,
    pub vcluster_count: u32,
    /// The BVH root (`GpuBvhNode`) of a virtual mesh.
    pub first_bvh_node: u32,
    /// The most nodes on one level of its BVH: a traversal queue must hold that many (0: walk
    /// every cluster instead).
    pub bvh_frontier: u32,
}

/// A BVH node of a virtual mesh (from [`fe_asset::vgeo::BvhNode`]; 64 bytes). Indices are
/// global: children into the node buffer, the leaf range into the BVH cluster list, whose
/// entries are global `GpuVCluster` indices.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct GpuBvhNode {
    /// Encloses every cluster's culling sphere below (mesh space).
    pub bounds: [f32; 4],
    /// Encloses every parent LOD sphere below; `lod_error` is their largest error.
    pub lod: [f32; 4],
    pub lod_error: f32,
    pub first_cluster: u32,
    /// 0 for an inner node.
    pub cluster_count: u32,
    pub reserved: u32,
    /// Child nodes (`u32::MAX` unused).
    pub children: [u32; 4],
}

/// Most triangles of a [`GpuChunk`]: the visibility buffer keeps a 7-bit triangle index, and
/// a mesh shader group emits three vertices per triangle (≤ 192 of its 256).
pub const CHUNK_TRIANGLES: u32 = 64;

/// A contiguous run of at most [`CHUNK_TRIANGLES`] triangles of one submesh: how regular meshes
/// enter the visibility buffer path as clusters.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct GpuChunk {
    /// Range in the scene index buffer.
    pub first_index: u32,
    pub triangle_count: u32,
    pub base_vertex: u32,
    pub material: u32,
}

/// A visible cluster: an instance slot and one of its mesh's chunks. Its index in the visible
/// cluster list is what the visibility buffer stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct VisCluster {
    pub instance: u32,
    pub chunk: u32,
}

/// Root constants of `Engine/Shaders/Visibility`: descriptor indices and the pass (each entry
/// uses a subset). Per-frame counts live in [`SceneFrame::vis`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct VisParams {
    /// `StructuredBuffer<GpuInstance>`.
    pub instances: u32,
    pub meshes: u32,
    /// `StructuredBuffer<GpuChunk>`.
    pub chunks: u32,
    /// The visible cluster list (`VisCluster`).
    pub clusters: u32,
    /// `uint[8]`: per region of the visible cluster list (hardware raster, then software from
    /// element `SceneFrame::vis.z`), its count and its raster dispatch's thread group counts.
    pub cluster_count: u32,
    /// `uint[4]`: the current raster ranges (hardware end and start, software end and start),
    /// for shaders of the passes that dispatch from `cluster_count` (a pass declares a buffer
    /// one way only).
    pub cluster_total: u32,
    /// The visibility buffer (`RWTexture2D<uint64_t>`).
    pub vis: u32,
    pub vertices: u32,
    /// `StructuredBuffer<uint>` scene indices.
    pub indices: u32,
    pub materials: u32,
    /// The linear scene color (UAV) the material pass writes.
    pub scene_color: u32,
    /// `DrawArgs` per draw (culling counts visible instances per draw).
    pub args: u32,
    /// `StructuredBuffer<GpuVCluster>`: every virtual geometry cluster.
    pub vclusters: u32,
    /// `ByteAddressBuffer`: every virtual geometry page.
    pub pages: u32,
    /// Visible instances of virtual meshes (`uint` slots).
    pub vinstances: u32,
    /// `uint[4]`: their count, then the selection dispatch's thread group counts.
    pub vinstance_count: u32,
    /// `StructuredBuffer<GpuBvhNode>` and the BVH cluster list (`uint`).
    pub bvh_nodes: u32,
    pub bvh_clusters: u32,
    /// The hierarchical depth buffer (`float` per texel, every mip level; see
    /// [`SceneFrame::hzb`]).
    pub hzb: u32,
    /// Instances the first pass found occluded (`uint` slots, the count at element 0).
    pub occluded_instances: u32,
    /// Virtual clusters the first pass found occluded (`VisCluster`, the count in element 0's
    /// `instance`).
    pub occluded_clusters: u32,
    /// `uint[8]`: the second pass's dispatches, occluded instances at 0, occluded clusters at
    /// byte 16.
    pub occlusion_args: u32,
    /// 1: the first pass (previous frame's depth), 2: the second (this frame's).
    pub pass: u32,
    /// The HZB level an `hzb_build` dispatch writes.
    pub hzb_level: u32,
    /// Streaming (M4.6): `uint` per global page, its byte offset in the page buffer
    /// (`0xFFFFFFFF`: not resident).
    pub page_table: u32,
    /// `uint` per global group: 1 if resident (selection may refine it).
    pub group_resident: u32,
    /// `RWStructuredBuffer<uint>` per global page: the frame that last touched it.
    pub page_stamps: u32,
    /// The page request list: count at element 0, then global pages.
    pub page_requests: u32,
    /// Virtual texture feedback (M5.3): `RWStructuredBuffer<uint>` per tile of every virtual
    /// texture, the frame that last requested it.
    pub vt_stamps: u32,
    /// The tile request list: count at element 0, then tile ids (`tile_base` + the tile's index).
    pub vt_requests: u32,
    /// Sun shadows (M6.4): the virtual shadow map's depth atlas (SRV) and page table
    /// (`StructuredBuffer<uint>`) the material pass samples (`frame.vsm.x` 0: none).
    pub shadow_atlas: u32,
    pub shadow_pages: u32,
}

/// Most HZB levels ([`SceneFrame::hzb_offsets0`] … `hzb_offsets3`).
pub const MAX_HZB_LEVELS: usize = 16;

/// A virtual geometry cluster on the GPU (from [`fe_asset::vgeo::VCluster`]; 144 bytes).
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct GpuVCluster {
    /// Byte offset of the cluster's data in its page (the page table gives the page's).
    pub data_offset: u32,
    pub vertex_count: u32,
    pub triangle_count: u32,
    /// `fe_asset::vgeo::attributes` flags.
    pub attributes: u32,
    pub q_min: [u32; 3],
    /// Bits per axis, 8 bits each (x lowest).
    pub q_bits: u32,
    /// The mesh's position grid: `origin + q * step`.
    pub origin: [f32; 3],
    pub step: f32,
    pub uv_min: [f32; 2],
    pub uv_scale: [f32; 2],
    /// Culling sphere (mesh space).
    pub bounds: [f32; 4],
    /// LOD sphere (centre, radius) and the parent's.
    pub lod: [f32; 4],
    pub parent_lod: [f32; 4],
    pub lod_error: f32,
    /// Infinite for roots.
    pub parent_error: f32,
    /// Scene material.
    pub material: u32,
    pub level: u32,
    /// Global page (an index into the page table).
    pub page: u32,
    /// Global index of the group it is a member of, and of the group that produced it
    /// (`0xFFFFFFFF`: none, a root or a source cluster).
    pub group: u32,
    pub producer: u32,
    pub reserved: u32,
}

/// `VisCluster::chunk` with this bit set names a [`GpuVCluster`] instead of a chunk.
pub const VGEO_CLUSTER: u32 = 1 << 31;

/// Visible clusters the visibility buffer can address (25 bits beside a 7-bit triangle): both
/// regions of the list (hardware and software raster) together.
pub const MAX_VISIBLE_CLUSTERS: u32 = 1 << 25;
/// Thread groups per dimension of a mesh dispatch.
pub const MESH_DISPATCH_WIDTH: u32 = 65_535;

/// One submesh draw: an index range drawn with one material. Every instance of its mesh that
/// survives culling is appended to the draw's visible list at `visible_offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct GpuDraw {
    /// Range in the scene index buffer.
    pub first_index: u32,
    pub index_count: u32,
    /// Added to every index in the vertex shader (`SV_VertexID` does not include it).
    pub base_vertex: u32,
    pub material: u32,
    /// Start of this draw's visible instance list (room for every instance of its mesh).
    pub visible_offset: u32,
    pub mesh: u32,
    pub reserved: [u32; 2],
}

/// A scene mesh vertex (pulled from a structured buffer; indexed draws).
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct SceneVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    /// Unit tangent and bitangent sign (MikkTSpace).
    pub tangent: [f32; 4],
    /// Texture coordinates, origin top left.
    pub uv: [f32; 2],
}

/// No texture: the material's factor alone.
pub const NO_TEXTURE: u32 = u32::MAX;
/// Set in a material's texture field for a virtual texture: the low bits index the virtual
/// texture table ([`GpuVirtualTexture`]). [`NO_TEXTURE`] is checked first.
pub const VT_TEXTURE_FLAG: u32 = 0x8000_0000;
/// A page table entry with no resident tile in its chain: sample the mip tail.
pub const VT_ENTRY_TAIL: u32 = u32::MAX;
/// Page table entry: atlas slot in bits 0..24, the level of the resident tile it points at in
/// bits 24..28 (the tile itself, or the nearest resident ancestor).
pub const VT_ENTRY_SLOT_BITS: u32 = 24;

/// A virtual texture as the scene shaders read it (virtual-texturing.md, M5.2).
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct GpuVirtualTexture {
    /// Texels across mip 0 (square, a power of two).
    pub size: u32,
    /// Levels `0..tail_level` are tiled; the tail texture holds `tail_level` and up.
    pub tail_level: u32,
    /// Page table element of level 0's tile (0, 0); levels follow, each row by row.
    pub page_table: u32,
    /// Bindless SRV of the mip tail texture.
    pub tail_texture: u32,
    /// Bindless SRV of the physical cache atlas of its format.
    pub atlas: u32,
    /// Atlas slots across: slot `s` is at texel (`s % across`, `s / across`) × 136.
    pub atlas_across: u32,
    /// 1 / the atlas width (and height) in texels.
    pub atlas_inv_size: f32,
    /// This texture's first tile among every virtual texture's tiles (feedback, M5.3).
    pub tile_base: u32,
}

/// A material as the scene shaders read it. Texture fields are bindless SRV indices,
/// [`VT_TEXTURE_FLAG`] | a virtual texture, or [`NO_TEXTURE`].
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct GpuMaterial {
    /// Linear RGBA factor.
    pub base_color: [f32; 4],
    /// Linear RGB (w unused).
    pub emissive: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    /// Alpha below this is discarded (0: opaque).
    pub alpha_cutoff: f32,
    /// Scales the dielectric F0 of 0.04 (0: no specular, the built-in meshes' look).
    pub specular: f32,
    pub base_color_texture: u32,
    pub normal_texture: u32,
    /// glTF packing: roughness in G, metallic in B.
    pub metallic_roughness_texture: u32,
    pub roughness_texture: u32,
    pub metallic_texture: u32,
    pub occlusion_texture: u32,
    pub emissive_texture: u32,
    /// The normal map's roughness companion (M6.2, `fe_asset::texture::RoughnessCompanion`):
    /// `(Δα²)^¼` the normals' spread adds, from the normal map's level 1.
    pub normal_roughness_texture: u32,
    /// The normal map's size in texels (its mip level from UV derivatives; shaders do not call
    /// `GetDimensions`, which breaks WARP in the material pass).
    pub normal_size: [f32; 2],
    /// The clear coat's weight (0: none) and roughness (the `standard-coat` program).
    pub coat: f32,
    pub coat_roughness: f32,
}

/// A material instance's row in the material table (D-031, docs/features/materials.md): the
/// table is one raw buffer holding a [`MATERIAL_TABLE_HEADER`], a row per
/// [`crate::mesh::MaterialId`], the parameter blocks the rows point at, then the instances'
/// material remaps (`(from, to)` id pairs, [`GpuInstance::materials`]). The standard program's
/// block is a [`GpuMaterial`]. Shaders read a material with `load_material` and remap it with
/// `instance_material` (`SceneShading.hlsli`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct GpuMaterialInstance {
    /// The program (low 16 bits, [`MATERIAL_PROGRAM_STANDARD`], [`MATERIAL_PROGRAM_UNLIT`],
    /// [`MATERIAL_PROGRAM_COAT`])
    /// and flags (high 16 bits,
    /// [`MATERIAL_FLAG_MASKED`]).
    pub program: u32,
    /// Byte offset of the instance's parameter block in the table.
    pub params: u32,
}

/// The standard program: metallic-roughness shading, its parameters a [`GpuMaterial`].
pub const MATERIAL_PROGRAM_STANDARD: u32 = 0;
/// The unlit program: the base colour and emissive as they are, display-referred like emissive
/// (`ShadingModel::Unlit`); its parameters a [`GpuMaterial`] too.
pub const MATERIAL_PROGRAM_UNLIT: u32 = 1;
/// The standard program with its clear coat lobe (a material with `coat` above 0): its
/// parameters a [`GpuMaterial`].
pub const MATERIAL_PROGRAM_COAT: u32 = 2;
/// Flag (in [`GpuMaterialInstance::program`]): the material is alpha tested.
pub const MATERIAL_FLAG_MASKED: u32 = 1 << 16;
/// Bytes before the material table's rows: the remap region's byte offset (a `u32`), padding.
pub const MATERIAL_TABLE_HEADER: usize = 16;

/// One indexed indirect draw: the `draw` root constant (draw index) and
/// `D3D12_DRAW_INDEXED_ARGUMENTS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct DrawArgs {
    pub draw: u32,
    pub index_count: u32,
    pub instance_count: u32,
    pub start_index: u32,
    pub base_vertex: i32,
    pub start_instance: u32,
}

// Root constants of `Engine/Shaders/Scene`: one struct per pass (or per group of passes that
// run together), each its own `ConstantBuffer<T> : register(b0)` in the shader, so a pass carries
// exactly what it reads and none is limited by the others. DXC refuses an entry that reads two of
// them. Passes that need nothing here (the probe updates, the reflection filters, the
// background) set no constants: their data is in [`SceneFrame`].

/// `scatter`: the delta upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct ScatterParams {
    /// `RWStructuredBuffer<GpuInstance>`.
    pub instances: u32,
    /// `StructuredBuffer<InstanceUpdate>` and the range of this frame's updates.
    pub updates: u32,
    pub update_first: u32,
    pub update_count: u32,
    /// Shadow caching (M6.5): if set, each update's old and new bounding spheres go here
    /// (`float4` pairs; radius < 0: not alive, or unchanged).
    pub moved: u32,
    /// Motion (M6.8): if set, each moved instance's previous transform goes here
    /// (`RWStructuredBuffer<GpuMotion>`), stamped with `motion_frame`.
    pub motion: u32,
    pub motion_frame: u32,
}

/// `clear`: every instance slot zeroed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct ClearParams {
    /// `RWStructuredBuffer<GpuInstance>` and its slots.
    pub instances: u32,
    pub capacity: u32,
}

/// `cull_reset` and `cull`: frustum culling into indirect draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct CullParams {
    /// `StructuredBuffer<GpuDraw>` and the draws in it.
    pub draws: u32,
    pub draw_count: u32,
    /// `DrawArgs` per draw (UAV).
    pub args: u32,
    /// `StructuredBuffer<GpuInstance>`, the slots in use, `StructuredBuffer<GpuMesh>` and the
    /// meshes in it.
    pub instances: u32,
    pub slots: u32,
    pub meshes: u32,
    pub mesh_count: u32,
    /// Visible instance indices (UAV): one list per draw (`GpuDraw::visible_offset`).
    pub visible: u32,
}

/// `vs` with `ps` or `ps_motion`: the forward path's indirect draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct DrawParams {
    /// `StructuredBuffer<GpuInstance>`, `<SceneVertex>`, the visible instance lists, `<GpuDraw>`
    /// and `<GpuMaterial>`.
    pub instances: u32,
    pub vertices: u32,
    pub visible: u32,
    pub draws: u32,
    pub materials: u32,
    /// Virtual texture feedback (M5.4): tile stamps and the tile request list (see
    /// [`VisParams::vt_stamps`]).
    pub vt_stamps: u32,
    pub vt_requests: u32,
    /// Draw index of the current indirect draw: last, because each indirect command writes it.
    pub draw: u32,
}

/// `light_cull_reset` and `light_cull` (M6.3): UAVs of the froxel records (`uint2` offset,
/// count), the light index list and its counter (`uint[2]`: allocated, dropped), and the list's
/// capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct LightCullParams {
    pub records: u32,
    pub indices: u32,
    pub counter: u32,
    pub capacity: u32,
}

/// The atmosphere's lookup table passes (M6.7): the tables, `RWStructuredBuffer<float4>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct AtmosphereParams {
    pub luts: u32,
}

/// The passes that trace the scene (`RtHit.hlsli`): the RT views (`rt_debug`, `rt_shading`,
/// `rt_reference`), the probe rays (`gi_trace`) and the reflection rays (`rt_reflect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct RtParams {
    /// `StructuredBuffer<GpuInstance>`, `<GpuMesh>`, `<SceneVertex>`, `<GpuDraw>` and
    /// `<GpuMaterial>`.
    pub instances: u32,
    pub meshes: u32,
    pub vertices: u32,
    pub draws: u32,
    pub materials: u32,
    /// The RT views' output (M7.1): `RWTexture2D<float4>`, colour and instance slot + 1.
    pub output: u32,
}

/// `reflect_composite` (M7.7): the scene colour the reflections are composited into (UAV).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct CompositeParams {
    pub scene_color: u32,
}

/// `exposure_clear` and `exposure_histogram` (M6.8): the linear scene colour (SRV) and the
/// histogram, `RWStructuredBuffer<uint>` (counts then sums).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct ExposureParams {
    pub scene_color: u32,
    pub histogram: u32,
}

/// `taa_resolve` (M6.8): the linear scene colour, the velocity and the history (SRVs), the new
/// history (UAV).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct TaaParams {
    pub scene_color: u32,
    pub velocity: u32,
    pub history: u32,
    pub output: u32,
}

/// `stability_measure` (GI v2 step 0): this frame's resolved colour, TAA's velocity and history
/// (SRVs), and the sums per 16 x 16 group (`RWStructuredBuffer<float4>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct StabilityParams {
    pub current: u32,
    pub velocity: u32,
    pub history: u32,
    pub sums: u32,
}

/// `resolve_ps`: the colour to show (SRV) and the tone curve
/// (M6.8, `Tonemapper::shader_value`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct ResolveParams {
    pub scene_color: u32,
    pub tonemap: u32,
}

/// One world-space debug line (`crate::debug::DebugDraw`, `Engine/Shaders/Debug`).
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct GpuDebugLine {
    /// The ends in world space (xyz); `a.w` is half the width in pixels, `b.w` unused.
    pub a: [f32; 4],
    pub b: [f32; 4],
    /// Linear RGB and alpha.
    pub color: [f32; 4],
}

/// Root constants of `Engine/Shaders/Debug`: the debug lines over the resolved frame.
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct DebugLineParams {
    /// Structured buffer of `GpuDebugLine`s (bindless) and this draw's first line in it.
    pub lines: u32,
    pub first: u32,
    /// The visibility buffer (SRV) whose depth hides lines behind surfaces; `u32::MAX`: none
    /// (the forward path), every line is drawn in full.
    pub vis: u32,
    /// The alpha scale of the parts of a line behind a surface.
    pub hidden: f32,
    /// The visibility buffer's size and the target's, in pixels.
    pub vis_size: [u32; 2],
    pub target_size: [u32; 2],
    /// TAA's jitter this frame in clip space units (x, y): taken back off the frame's
    /// view-projection (`SceneFrame`, `b1`), since lines go over the resolved frame.
    pub jitter: [f32; 2],
    /// HDR targets: colours are written linear times this; 0: sRGB-encoded (SDR).
    pub linear_scale: f32,
    /// How much nearer than a surface's depth, as a fraction of it, a line must be to count as
    /// in front (lines drawn on a surface stay visible).
    pub depth_bias: f32,
    /// The camera's near plane distance: segments are cut where they cross it.
    pub near: f32,
    pub reserved: [u32; 3],
}

/// Root constants of `Engine/Shaders/Select`: what a tool's click hits, and the outline of
/// selected and hovered instances (visibility path).
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct SelectParams {
    /// The visibility buffer (SRV), the visible cluster list and the instances.
    pub vis: u32,
    pub clusters: u32,
    pub instances: u32,
    /// The picks' output, `RWStructuredBuffer<uint>`: per pick, the instance slot hit
    /// (`u32::MAX`: nothing), then the reversed depth's bits; this pick's is `pick_index`.
    pub pick: u32,
    /// The pixel picked, in visibility buffer pixels.
    pub pick_pixel: [u32; 2],
    /// The visibility buffer's size and the target's, in pixels.
    pub vis_size: [u32; 2],
    pub target_size: [u32; 2],
    /// The outline's width in target pixels.
    pub width: f32,
    /// How much of the colour tints hovered surfaces (selected ones get only the outline).
    pub fill: f32,
    /// The outline's colour (sRGB-encoded, straight alpha).
    pub color: [f32; 4],
    pub pick_index: u32,
    /// The colour's alpha scale for hovered instances.
    pub hover: f32,
    pub reserved: [u32; 2],
}

/// An instance's transform before this frame's scatter upload moved it (M6.8, motion
/// vectors): valid when `frame` is the renderer frame being drawn.
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct GpuMotion {
    pub transform: [[f32; 4]; 3],
    pub frame: u32,
    pub reserved: [u32; 3],
}

/// Per-frame constants of `Engine/Shaders/Scene` (root CBV `b1`).
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct SceneFrame {
    pub view_projection: [[f32; 4]; 4],
    /// Frustum planes (left, right, bottom, top, near, far): `dot(n, p) + d >= 0` inside.
    pub plane0: [f32; 4],
    pub plane1: [f32; 4],
    pub plane2: [f32; 4],
    pub plane3: [f32; 4],
    pub plane4: [f32; 4],
    pub plane5: [f32; 4],
    /// Sun (M6.1): world-space direction towards it (xyz), the exposure multiplier (w; shading
    /// writes pre-exposed luminance).
    pub sun_direction: [f32; 4],
    /// Linear RGB background.
    pub background: [f32; 4],
    /// World-space camera position (w unused).
    pub camera: [f32; 4],
    /// The material sampler (anisotropic, wrap).
    pub sampler: u32,
    /// Virtual textures (M5): bindless SRVs of the [`GpuVirtualTexture`] table and of the page
    /// table (`uint` entries), and the feedback frame number (tile stamps; never 0).
    pub vt: [u32; 3],
    /// Inverse of `view_projection` (the visibility buffer's material pass rebuilds rays).
    pub inverse_view_projection: [[f32; 4]; 4],
    /// Render size in pixels and its reciprocal.
    pub viewport: [f32; 4],
    /// Visibility path counts: instance slots, meshes, visible cluster list capacity, virtual
    /// instance list capacity.
    pub vis: [u32; 4],
    /// LOD selection: pixels per world unit at distance 1 (`height / (2 tan(fov_y / 2))`),
    /// the error threshold in pixels, the software raster threshold in pixels (clusters at most
    /// this wide and high on screen; 0: off); w unused.
    pub lod: [f32; 4],
    /// Debug view (`DebugView`), the streaming frame number (page stamps), the page request
    /// list's capacity, unused.
    pub debug: [u32; 4],
    /// The previous frame's `view_projection` (the first occlusion pass tests against the
    /// previous frame's depth, so it projects with the previous camera).
    pub prev_view_projection: [[f32; 4]; 4],
    /// HZB: level 0 width and height (half the render size, rounded up), levels, flags (bit 0:
    /// occlusion on, bit 1: the HZB holds the previous frame's depth at this size).
    pub hzb: [u32; 4],
    /// Element offset of each HZB level in the HZB buffer (levels 0–3, 4–7, 8–11, 12–15).
    pub hzb_offsets0: [u32; 4],
    pub hzb_offsets1: [u32; 4],
    pub hzb_offsets2: [u32; 4],
    pub hzb_offsets3: [u32; 4],
    /// Sun illuminance in lux, per channel (rgb); w unused.
    pub sun_illuminance: [f32; 4],
    /// Uniform sky luminance in nits, per channel (rgb); w unused.
    pub sky: [f32; 4],
    /// Local lights: count, bindless SRV of the [`GpuLight`] view of the upload ring, the first
    /// light's element in it; flags (bit 0: multiple-scattering energy compensation).
    pub lights: [u32; 4],
    /// The BRDF lookup table: bindless SRV (`float4` entries), entries per axis; z, w unused.
    pub dfg: [u32; 4],
    /// The camera's basis (M6.3, view space for light culling): right with `tan(fov_x / 2)`,
    /// up with `tan(fov_y / 2)`, forward (w unused).
    pub view_right: [f32; 4],
    pub view_up: [f32; 4],
    pub view_forward: [f32; 4],
    /// Clustered lights: bindless SRVs of the froxel records and of the light index list, tiles
    /// across and down.
    pub clusters: [u32; 4],
    /// Froxel depth slices: near plane, `slices / ln(far / near)`, far plane; w unused.
    pub cluster_depth: [f32; 4],
    /// Sun shadows (M6.4, `Vsm.hlsli`): enabled (bit 0), the depth atlas's height in texels, its
    /// physical pages, its pages across.
    pub vsm: [u32; 4],
    /// The sun's light space: x and y across the shadow map (w: level 0's width in metres and
    /// the depth range's half-length in metres), z the direction light travels (w: the camera's
    /// light-space depth relative to the shadow cache's depth origin).
    pub vsm_x: [f32; 4],
    pub vsm_y: [f32; 4],
    pub vsm_z: [f32; 4],
    /// The camera's absolute light-space position (the clipmap snaps to it).
    pub vsm_camera: [f32; 4],
    /// Local light shadows (M6.5): the shadow views' SRV (over the upload ring), their count,
    /// the first view's element in it; w unused.
    pub vsm_local: [u32; 4],
    /// Soft shadows (M6.6): `tan` of the sun's angular radius (0: hard), contact shadows' ray
    /// length in metres (0: off) and the thickness assumed behind depth, w: 1 if local lights'
    /// radii soften their shadows.
    pub soft: [f32; 4],
    /// Sky and atmosphere (M6.7, `Atmosphere.hlsli`): bindless SRV of the lookup tables
    /// (`StructuredBuffer<float4>`), flags ([`ATMOSPHERE_ON`], [`ATMOSPHERE_FOG`]); z, w unused.
    pub atmosphere: [u32; 4],
    /// The atmosphere (km and per km): Rayleigh scattering (rgb) and scale height; Mie
    /// scattering, absorption, scale height, anisotropy; ozone absorption (rgb) and its peak's
    /// altitude; the ground's and the top's radii and the ozone tent's half-width (w unused);
    /// the ground's albedo (w unused).
    pub atmosphere_rayleigh: [f32; 4],
    pub atmosphere_mie: [f32; 4],
    pub atmosphere_ozone: [f32; 4],
    pub atmosphere_planet: [f32; 4],
    pub atmosphere_ground: [f32; 4],
    /// The camera relative to the planet's centre in km, and km per world unit (w).
    pub atmosphere_camera: [f32; 4],
    /// The sun's illuminance outside the atmosphere in lux, tinted (rgb; the tables are per lux
    /// of it), and the cosine of its disc's angular radius (w; 1: no disc).
    pub atmosphere_sun: [f32; 4],
    /// Height fog: extinction per metre at its height, the height, the falloff per metre, the
    /// phase function's anisotropy; its albedo (rgb, w unused).
    pub fog: [f32; 4],
    pub fog_albedo: [f32; 4],
    /// TAA (M6.8): this frame's sub-pixel jitter in render pixels (x right, y down: the scene
    /// shows the point at `pixel centre − jitter`), then the previous frame's.
    pub jitter: [f32; 4],
    /// TAA: output width and height, 1 if the history is valid, the exposure ratio from the
    /// previous frame to this one (the history is pre-exposed).
    pub taa: [f32; 4],
    /// Motion vectors (M6.8): bindless SRV of the [`GpuMotion`] buffer, UAV of the velocity
    /// texture (0: none), the frame number motion records are valid for; w unused.
    pub motion: [u32; 4],
    /// The display (M6.8): 1 for HDR (the resolve pass writes scRGB nits / 80), 0 for SDR;
    /// paper white and peak in nits; the HDR tone curve's input scale (M6.12,
    /// `exposure::hdr_curve_scale`).
    pub display: [f32; 4],
    /// Ray tracing (M7.1): the TLAS view (`RaytracingAccelerationStructure`; `u32::MAX`: none),
    /// its instance count, the scene index buffer's view (`StructuredBuffer<uint>`, M7.2), hit
    /// shading's local light budget (shadow rays for the strongest lights, bits 0–7).
    pub rt: [u32; 4],
    /// The reference path tracer on the scene (M7.2): UAVs of its running mean (rgb, w: valid
    /// samples) and Welford sum of squared deviations (rgb, w: invalid samples), the samples
    /// already accumulated (0: start over), the samples to add this frame.
    pub rt_reference: [u32; 4],
    /// The reference's path vertices at most (1: direct light only), the bounce from which
    /// Russian roulette runs, the seed, flags ([`RT_REFERENCE_PIXEL_CENTER`]).
    pub rt_settings: [u32; 4],
    /// Local lights for ray hits (M7.2, `fe_render::rt_lights`): the light grid's minimum
    /// corner (w unused) and cell size (w unused); the `StructuredBuffer<uint>` view of its
    /// words, their first element, the global lights' count, flags
    /// ([`RT_LIGHT_GRID_CELLS`], [`RT_LIGHT_GRID_CLAMPED`]).
    pub rt_light_origin: [f32; 4],
    pub rt_light_cell: [f32; 4],
    pub rt_light_grid: [u32; 4],
    /// Probe GI (M7.3, `fe_render::gi`): SRVs of the irradiance and visibility atlases, the
    /// linear clamp sampler they are read with, flags ([`GI_ON`], [`GI_DEBUG`], [`GI_HISTORY`], [`GI_RESTART`]).
    pub gi: [u32; 4],
    /// The grid's first probe (xyz) and the spacing between probes (w, metres).
    pub gi_origin: [f32; 4],
    /// Probes along x, y and z; rays each probe traces this frame.
    pub gi_probes: [u32; 4],
    /// The update's UAVs: the rays (radiance, distance), the irradiance and visibility
    /// atlases; the update's random seed.
    pub gi_update: [u32; 4],
    /// The share of a probe's previous value an update keeps this frame (0 after a reset), the
    /// distance visibility saturates at (metres), the surface bias along the normal and towards
    /// the viewer (in probe spacings).
    pub gi_params: [f32; 4],
    /// The rotation of this frame's ray directions (rows; w unused).
    pub gi_rotation0: [f32; 4],
    pub gi_rotation1: [f32; 4],
    pub gi_rotation2: [f32; 4],
    /// The update's history of each irradiance texel (M7.4, adaptive hysteresis): the UAV of
    /// its drift and noise (two halves per texel); the UAV of the probe states (M7.5); unused.
    pub gi_history: [u32; 4],
    /// The clipmap (M7.5): bindless SRV of the cascades' [`GpuGiCascade`] records (over the
    /// upload ring), the first record's element, the cascade count, the SRV of the probe states
    /// ([`GpuProbe`], one per probe of every cascade).
    pub gi_cascades: [u32; 4],
    /// The probes' light gathered for shading (M7.9, `vis_gi_gather`; visibility path with probe
    /// GI; half the render size, texel i for the 2 x 2 pixels from 2i): SRVs of the diffuse
    /// lobe's irradiance with the clipmap's coverage and of the specular lobe's with the view
    /// depth it was gathered at (`Rgba16Float`, scaled like the atlas; depth 0: background), then
    /// their UAVs.
    pub gi_gather: [u32; 4],
    /// The normals the gather was made at (`R32Uint`: 10 bits an axis, [-1, 1] as 0 to 1022),
    /// which shading's upsampling weighs: SRV, UAV; unused.
    pub gi_gather_normal: [u32; 4],
    /// The world radiance cache (GI v2 step 1, [`crate::radiance_cache`]; with [`GI_CACHE`]): UAVs
    /// of the slots' key fingerprints (`uint`: 0 empty, 1 a tombstone), of their entries
    /// ([`GpuCacheEntry`]), of the update list (a header of 8 words, then slots) and of the slots'
    /// claims (`uint64_t`, RadianceCache.hlsli).
    pub gi_cache: [u32; 4],
    /// The finest level's cell size (metres), the distance the finest level reaches (metres;
    /// each level after reaches twice as far with cells twice as large); z, w unused.
    pub gi_cache_grid: [f32; 4],
    /// The slot mask (slots - 1), the cache's frame number, the update list's capacity; w
    /// unused.
    pub gi_cache_table: [u32; 4],
    /// Warm rays from the camera this frame, the longest running mean an entry keeps (updates),
    /// the frames an unused entry lives, the UAV of the update results (`float4` a listed entry).
    pub gi_cache_work: [u32; 4],
    /// Screen probes (GI v2 step 2, [`crate::screen_probes`]; with the cache, visibility path):
    /// UAVs of this frame's probes ([`GpuScreenProbe`], one per 16 x 16 tile, row by row), of
    /// last frame's, of this frame's cells (`float4` per probe x 64: radiance arriving from the
    /// cell's direction, lux / sr unexposed, and the distance to what it came from) and of last
    /// frame's.
    pub gi_screen: [u32; 4],
    /// Tiles across and down, the UAV of the probes' irradiance (`float4` per probe x 36: a 6 x 6
    /// octahedral hemisphere about the probe's normal of the cosine-weighted mean radiance, lux /
    /// sr unexposed, rgb), flags ([`SCREEN_PROBES_ON`],
    /// [`SCREEN_PROBES_HISTORY`]) with the probes' frame number from bit 8.
    pub gi_screen_grid: [u32; 4],
    /// UAVs of the cells' light's mean directions (`uint` per probe x 64: world, octahedral, 16
    /// bits an axis; luminance-weighted), this frame's and last frame's; z, w unused.
    pub gi_screen_directions: [u32; 4],
    /// The cell size's factor (metres per metre of view distance: about 8 pixels' footprint),
    /// the longest running mean a cell keeps (frames), the weight of the world cache's light in a
    /// new probe (frames); w unused.
    pub gi_screen_params: [f32; 4],
    /// Ground-truth ambient occlusion (M7.6, [`crate::gtao`]; visibility path): the SRV of the
    /// blurred half-resolution result shading reads, the UAVs of the raw result and of the
    /// blurred one, flags ([`GTAO_ON`]) with the frame number its noise advances by from bit 8
    /// (TAA; 0 without).
    pub ao: [u32; 4],
    /// The radius occluders count within (metres), the largest radius on screen
    /// (full-resolution pixels), slices per texel and steps per side (whole numbers).
    pub ao_params: [f32; 4],
    /// GTAO's half-resolution reversed depth (M7.9; `float`, texel i holding full-resolution
    /// pixel 2i), which its taps read: its SRV and UAV (then unused).
    pub ao_depth: [u32; 4],
    /// RT reflections (M7.7, [`crate::reflections`]; visibility path): UAVs of the surfaces
    /// shading hands over (full resolution: octahedral normal, perceptual roughness, distance
    /// from the camera; 0: none), of their reflections' weights (full resolution: rgb, w the
    /// geometric normal's octahedral 16-bit pair as bits) and of the rays' results (half
    /// resolution: pre-exposed radiance, hit distance; w < 0: no surface), flags
    /// ([`REFLECT_ON`], [`REFLECT_HISTORY`]) with the frame number from bit 8.
    pub reflect: [u32; 4],
    /// The temporal accumulation's UAVs: the history read (radiance, frames) and written, and
    /// the view depths they were made at with their luminance's second moments (read,
    /// written).
    pub reflect_history: [u32; 4],
    /// The roughness up to which surfaces get reflections, the roughness below which they get
    /// nothing else, the exposure ratio from the history's frame to this one, the longest
    /// running mean in frames.
    pub reflect_params: [f32; 4],
    /// The UAV of the denoised result composited into the scene colour; y, z, w unused.
    pub reflect_output: [u32; 4],
    /// Volumetric fog (M7.8, [`crate::fog`]; visibility path): UAVs of the froxels' history
    /// read and written (pre-exposed light scattered towards the camera per metre, extinction
    /// per metre) and of the integrated volume (pre-exposed light scattered towards the camera
    /// from it to each froxel's far side, transmittance), flags ([`FOG_VOLUME_ON`],
    /// [`FOG_VOLUME_HISTORY`]).
    pub fog_volume: [u32; 4],
    /// The froxel grid: froxels across and down, depth slices, a froxel's width in pixels.
    pub fog_grid: [u32; 4],
    /// The volume's distance (view depth in metres), the share of the history kept this frame
    /// (0: none), the exposure ratio from the history's frame to this one; w unused.
    pub fog_params: [f32; 4],
    /// This frame's sample position within each froxel, in froxels from its centre (xyz); w
    /// unused.
    pub fog_jitter: [f32; 4],
    /// The integrated volume's SRV and the linear clamp sampler `fog_apply` reads it with, the
    /// UAV of the ambient light's coarse grid (with probe GI); w unused.
    pub fog_lookup: [u32; 4],
    /// Shading bins (D-031; visibility path): the UAV of the bins (per bin, its dispatch's group
    /// counts and its tile count), the UAV of the tile lists (the bins' counts first, then
    /// each bin's list), the entries of one bin's list, the bins.
    pub bins: [u32; 4],
}

/// Shading bins (D-031, `vis_classify`): the background, then one per material program.
pub const SHADING_BINS: u32 = 4;

/// One cascade of the probe clipmap (M7.5, `Probes.hlsli`): its grid's first probe as a world
/// cell (in this cascade's spacings), the spacing in metres, its first probe's index among all
/// cascades' probes, and how many frames apart each probe is updated.
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct GpuGiCascade {
    pub origin: [i32; 3],
    pub spacing: f32,
    pub first_probe: u32,
    pub period: u32,
    pub reserved: [u32; 2],
}

/// A probe's state (M7.5), kept across frames by its storage slot: the offset relocation moved
/// it by (metres), its updates since it started (its running mean), the world cell it holds
/// (another cell: it just entered the grid and starts over), [`GI_PROBE_SCHEDULED`] |
/// [`GI_PROBE_INACTIVE`], and whether its light changed at its last update (scheduled again).
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct GpuProbe {
    pub offset: [f32; 3],
    pub updates: u32,
    pub cell: [i32; 3],
    pub flags: u32,
    pub changed: u32,
    pub reserved: [u32; 3],
}

/// An entry of the world radiance cache (GI v2 step 1, `RadianceCache.hlsli`): the irradiance
/// arriving at a surface in its cell facing its axis (lux, unexposed), its updates (its running
/// mean's length), the surface point that allocated it
/// with its geometric normal (octahedral,
/// 16 bits an axis), where its own rays leave from, the cache frame a lookup last used it and the
/// one it was last updated at, the variance of its updates' luminance estimates, and its axis (0
/// to 5: +x, -x, +y, -y, +z, -z) with `CACHE_SECONDARY` (allocated by update rays) in `flags`.
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct GpuCacheEntry {
    pub irradiance: [f32; 3],
    pub updates: u32,
    pub position: [f32; 3],
    pub normal: u32,
    pub last_used: u32,
    pub last_updated: u32,
    pub luma_m2: f32,
    pub flags: u32,
}

/// A screen probe (GI v2 step 2, `Scene.hlsl` `screen_probe_trace`): the surface point it sits
/// on, its geometric normal (octahedral, 16 bits an axis; facing the camera), its view depth (0:
/// the tile shows no surface, no probe), its pixel (x | y << 16) and the frames its cells' running
/// mean has (0: it started this frame).
#[derive(Debug, Clone, Copy, PartialEq, Default, GpuStruct)]
#[repr(C)]
pub struct GpuScreenProbe {
    pub position: [f32; 3],
    pub normal: u32,
    pub depth: f32,
    pub pixel: u32,
    pub history: u32,
    pub reserved: u32,
}

/// `GpuProbe::flags`: updated this frame; inside geometry (its rays see back faces: shading skips
/// it, and it is updated less often).
pub const GI_PROBE_SCHEDULED: u32 = 1;
pub const GI_PROBE_INACTIVE: u32 = 2;

/// `SceneFrame::gi` flags: probe GI lights shading; the GI debug view (the probes' irradiance on
/// white surfaces); the atlases hold earlier frames' probes (M7.4: the probe rays' hits read them,
/// a bounce more each frame); every probe starts over this frame (the distant light jumped,
/// [`crate::lighting::DistantLight::changed_abruptly`]: the probes' light is no longer theirs).
pub const GI_ON: u32 = 1;
pub const GI_DEBUG: u32 = 2;
pub const GI_HISTORY: u32 = 4;
pub const GI_RESTART: u32 = 8;
/// GI from the world radiance cache (GI v2 step 1) in place of the probes.
pub const GI_CACHE: u32 = 16;

/// `SceneFrame::gi_screen_grid` flags (GI v2 step 2): the screen probes light the view this
/// frame (placed and traced, the gather reads them); last frame's probes are this view's (else
/// every probe starts over).
pub const SCREEN_PROBES_ON: u32 = 1;
pub const SCREEN_PROBES_HISTORY: u32 = 2;

/// `SceneFrame::ao` flags (M7.6): GTAO computed this frame (shading reads it).
pub const GTAO_ON: u32 = 1;

/// `SceneFrame::reflect` flags (M7.7): RT reflections this frame (shading hands surfaces over);
/// the temporal history holds an earlier frame of this view's reflections.
pub const REFLECT_ON: u32 = 1;
pub const REFLECT_HISTORY: u32 = 2;

/// `SceneFrame::fog_volume` flags (M7.8): volumetric fog this frame (shading reads the volume);
/// the history holds an earlier frame of this view's froxels.
pub const FOG_VOLUME_ON: u32 = 1;
pub const FOG_VOLUME_HISTORY: u32 = 2;

/// `SceneFrame::rt_light_grid` flags: the grid has cells (some light has a range); some ranged
/// light reaches past it.
pub const RT_LIGHT_GRID_CELLS: u32 = 1;
pub const RT_LIGHT_GRID_CLAMPED: u32 = 2;

/// `SceneFrame::rt_settings` flag: primary rays through pixel centres (no box filter).
pub const RT_REFERENCE_PIXEL_CENTER: u32 = 1;

/// `SceneFrame::atmosphere` flags: an atmosphere (the sky lights the scene and is the
/// background), height fog.
pub const ATMOSPHERE_ON: u32 = 1;
pub const ATMOSPHERE_FOG: u32 = 2;

/// One perspective view of a shadowed local light (M6.5, `Vsm.hlsli`): a spot light's cone, or
/// one face of a point light's cube. Its virtual map is 4096² texels in 128² pages, with mips.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct GpuShadowView {
    /// World to clip, reversed and infinite: `z = near`, `w` the depth along the view's axis
    /// (so depth is `near / w`, 1 at the near plane). Stored like `SceneFrame::view_projection`.
    pub view_projection: [[f32; 4]; 4],
    /// The light's position; w the near plane.
    pub position: [f32; 4],
    /// The view's axis; w `tan` of half its field of view (square).
    pub forward: [f32; 4],
    /// The light's range (0: unlimited).
    pub range: f32,
    /// `SHADOW_VIEW_RESET`: the view changed, its cached pages are stale.
    pub flags: u32,
    pub reserved: [u32; 2],
}

/// `GpuShadowView::flags`: forget the view's cached pages.
pub const SHADOW_VIEW_RESET: u32 = 1;
/// `GpuLight::shadow` of an unshadowed light.
pub const NO_SHADOW: u32 = u32::MAX;
/// Shadow views a frame can hold (a spot light takes one, a point light six).
pub const MAX_SHADOW_VIEWS: u32 = 64;

/// Root constants of `Engine/Shaders/Shadows` (virtual shadow maps, M6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, GpuStruct)]
#[repr(C)]
pub struct ShadowParams {
    /// The visibility buffer (SRV).
    pub vis: u32,
    /// `uint` per virtual page: marked this frame.
    pub marks: u32,
    /// `uint` per page (absolute coordinates wrapped per level, kept across frames):
    /// `0x80000000 | 0x40000000 (rendered this frame) | physical page`, or 0.
    pub page_table: u32,
    /// The pages to render this frame: count at element 0, then `page | physical page << 18`.
    pub render_list: u32,
    pub instances: u32,
    pub meshes: u32,
    pub chunks: u32,
    pub vertices: u32,
    pub indices: u32,
    /// `uint4` items: instance, chunk (or `VGEO_CLUSTER |` virtual cluster), physical page,
    /// virtual page.
    pub items: u32,
    /// `uint[5]`: item count, dropped items, then the mesh dispatch's group counts.
    pub item_count: u32,
    /// `uint[1]`: the item count, for the mesh pass.
    pub item_total: u32,
    pub item_capacity: u32,
    /// Instance slots in use.
    pub slots_in_use: u32,
    /// `uint2` (instance, virtual page | physical page << 18) per caster and page it meets,
    /// after a count in element 0's x.
    pub pairs: u32,
    /// `uint[4]`: dropped pairs, then the expand dispatch's group counts (indirect at byte 4).
    pub pair_args: u32,
    pub pair_capacity: u32,
    /// Virtual geometry casters: clusters, the page buffer and its table (global page to byte
    /// offset), group residency, and each mesh's BVH.
    pub vclusters: u32,
    pub vgeo_pages: u32,
    pub vgeo_table: u32,
    pub group_resident: u32,
    pub bvh_nodes: u32,
    pub bvh_clusters: u32,
    /// Caching (M6.5): `uint4` per physical page (its table index and state, its absolute page
    /// coordinates, the frame it was last needed), kept across frames.
    pub slot_info: u32,
    /// Marked pages not cached: count, then pages.
    pub need: u32,
    /// Physical pages not needed this frame: three counts (free, old, recent), then three lists
    /// of `pool` entries.
    pub avail: u32,
    /// The clear pass's mesh dispatch (one group per page to render).
    pub render_args: u32,
    /// `float4` bounding spheres of instances that changed this frame (old and new; radius < 0:
    /// none), from the scene's scatter upload; `moved_count` of them.
    pub moved: u32,
    pub moved_count: u32,
    /// `SHADOW_RESET | SHADOW_PROVISIONAL | SHADOW_REFRESH` (scene_gpu).
    pub flags: u32,
    pub frame_index: u32,
}

/// Levels of the sun's shadow clipmap.
pub const VSM_LEVELS: u32 = 16;
/// Pages across each level, texels across each page.
pub const VSM_PAGES: u32 = 128;
pub const VSM_PAGE: u32 = 128;

/// Pixels across a light-culling tile (M6.3).
pub const CLUSTER_TILE: u32 = 32;
/// Depth slices of the froxel grid.
pub const CLUSTER_SLICES: u32 = 32;

/// `SceneFrame::lights` flag: multiple-scattering energy compensation.
pub const LIGHTING_ENERGY_COMPENSATION: u32 = 1;

/// A point or spot light on the GPU (M6.1; [`crate::lighting::LocalLight`]).
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct GpuLight {
    /// World-space position.
    pub position: [f32; 3],
    /// Distance where the light fades to nothing; 0: unlimited.
    pub range: f32,
    /// Luminous intensity in candela, per channel.
    pub intensity: [f32; 3],
    /// 0: point, 1: spot.
    pub kind: u32,
    /// A spot light's axis (where it points).
    pub direction: [f32; 3],
    /// Cone falloff: `saturate(cos · scale + offset)²` (a point light: scale 0, offset 1).
    pub spot_scale: f32,
    pub spot_offset: f32,
    /// Its first shadow view (a point light's six follow), or [`NO_SHADOW`].
    pub shadow: u32,
    /// Radius of the emitting sphere in metres: penumbra size (M6.6; 0: hard shadows).
    pub radius: f32,
    /// [`LIGHT_CASTS_SHADOWS`] (M7.2: ray traced shadows follow it; `shadow` is only whether
    /// the light got shadow map views).
    pub flags: u32,
}

/// [`GpuLight::flags`]: the light casts shadows.
pub const LIGHT_CASTS_SHADOWS: u32 = 1;

/// Root constants of `Engine/Shaders/Reference` (GPU reference path tracer, D-024): samples
/// `first_sample .. first_sample + sample_count` of every pixel, descriptor indices of the
/// scene and the accumulation buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, GpuStruct)]
#[repr(C)]
pub struct RefPass {
    pub first_sample: u32,
    pub sample_count: u32,
    pub width: u32,
    pub height: u32,
    pub tlas: u32,
    /// `StructuredBuffer<float3>` world-space vertex positions.
    pub positions: u32,
    /// `StructuredBuffer<uint3>` triangle indices (counter-clockwise front faces).
    pub indices: u32,
    /// `StructuredBuffer<uint>` material per triangle.
    pub triangle_materials: u32,
    /// `StructuredBuffer<RefMaterial>`.
    pub materials: u32,
    /// `StructuredBuffer<RefEmissive>`, power CDF over emissive triangles.
    pub emissive: u32,
    /// `StructuredBuffer<RefLight>`: point lights, then directional lights.
    pub lights: u32,
    /// `RWStructuredBuffer<float4>`: running mean (rgb) and valid sample count (w).
    pub mean: u32,
    /// `RWStructuredBuffer<float4>`: Welford sum of squared deviations (rgb), invalid
    /// samples (w).
    pub m2: u32,
}

/// Per-render constants of `Engine/Shaders/Reference` (root CBV `b1`).
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct RefFrame {
    pub origin: [f32; 3],
    pub max_depth: u32,
    /// Unit view direction.
    pub forward: [f32; 3],
    pub roulette_depth: u32,
    /// Camera right × tan(fov/2) × aspect.
    pub right: [f32; 3],
    /// Strategy (bits 0-1: MIS, light, BSDF), terms (bit 2 emitted, 3 direct, 4 indirect),
    /// pixel-center filter (bit 5), sky present (bit 6).
    pub flags: u32,
    /// Camera up × tan(fov/2).
    pub up: [f32; 3],
    pub seed_lo: u32,
    /// Uniform sky radiance.
    pub sky: [f32; 3],
    pub seed_hi: u32,
    pub emissive_count: u32,
    pub point_count: u32,
    pub directional_count: u32,
    /// Sum of emissive weights (the CDF's last value).
    pub emissive_total: f32,
}

/// A material of the GPU reference path tracer (the `fe_ref` materials).
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct RefMaterial {
    pub base_color: [f32; 3],
    pub metallic: f32,
    /// Emitted radiance (zero for non-emitters).
    pub emission: [f32; 3],
    pub roughness: f32,
    /// 0 Lambert (albedo = base color), 1 standard metallic-roughness, 2 black.
    pub kind: u32,
    /// Emits from both faces (otherwise the counter-clockwise front face only).
    pub two_sided: u32,
    pub pad0: u32,
    pub pad1: u32,
}

/// An emissive triangle in the light-selection CDF.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct RefEmissive {
    pub triangle_index: u32,
    /// Cumulative weight up to and including this triangle.
    pub cdf: f32,
    /// This triangle's weight (area × luminance × faces).
    pub weight: f32,
    pub pad: u32,
}

/// A punctual light: point (position, intensity) or directional (direction towards the
/// light, irradiance).
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct RefLight {
    pub vector: [f32; 3],
    pub pad0: f32,
    pub value: [f32; 3],
    pub pad1: f32,
}

/// Layout parity probe: vectors, a matrix and scalars in the order that breaks naive packing
/// (`float3` followed by `uint`, `float2` before a matrix). `Engine/Shaders/Test/LayoutProbe`
/// fills these on the GPU and tests read them back as this Rust struct.
#[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
#[repr(C)]
pub struct LayoutProbe {
    pub position: [f32; 3],
    pub id: u32,
    pub color: [f32; 4],
    pub scale: [f32; 2],
    pub flags: u32,
    pub transform: [[f32; 4]; 3],
    pub offset: [i32; 3],
}

impl LayoutProbe {
    /// The values the probe shader writes for element `i` (kept in sync with the shader).
    pub fn expected(i: u32) -> LayoutProbe {
        let f = i as f32;
        LayoutProbe {
            position: [f, f + 0.5, f + 0.25],
            id: i * 3 + 1,
            color: [f * 0.125, 1.0, 2.0, 3.0],
            scale: [f * 2.0, -f],
            flags: 0xA000_0000 | i,
            transform: [
                [1.0, 2.0, 3.0, f],
                [4.0, 5.0, 6.0, f + 1.0],
                [7.0, 8.0, 9.0, f + 2.0],
            ],
            offset: [-(i as i32), i as i32, 7],
        }
    }
}

/// Every GPU-shared struct, dependencies first (header generation order).
pub fn gpu_types() -> Vec<GpuStructInfo> {
    vec![
        info::<FillParams>(),
        info::<ComposeParams>(),
        info::<ProbeParams>(),
        info::<RayQueryParams>(),
        info::<AtomicsParams>(),
        info::<OverlayInstance>(),
        info::<OverlayParams>(),
        info::<GpuInstance>(),
        info::<InstanceUpdate>(),
        info::<GpuMesh>(),
        info::<GpuChunk>(),
        info::<VisCluster>(),
        info::<VisParams>(),
        info::<GpuVCluster>(),
        info::<GpuBvhNode>(),
        info::<GpuDraw>(),
        info::<SceneVertex>(),
        info::<GpuMaterial>(),
        info::<GpuMaterialInstance>(),
        info::<GpuVirtualTexture>(),
        info::<DrawArgs>(),
        info::<ScatterParams>(),
        info::<ClearParams>(),
        info::<CullParams>(),
        info::<DrawParams>(),
        info::<LightCullParams>(),
        info::<AtmosphereParams>(),
        info::<RtParams>(),
        info::<CompositeParams>(),
        info::<ExposureParams>(),
        info::<TaaParams>(),
        info::<StabilityParams>(),
        info::<ResolveParams>(),
        info::<SelectParams>(),
        info::<GpuDebugLine>(),
        info::<DebugLineParams>(),
        info::<SceneFrame>(),
        info::<GpuLight>(),
        info::<GpuShadowView>(),
        info::<GpuMotion>(),
        info::<GpuGiCascade>(),
        info::<GpuProbe>(),
        info::<GpuCacheEntry>(),
        info::<GpuScreenProbe>(),
        info::<ShadowParams>(),
        info::<LayoutProbe>(),
        info::<RefPass>(),
        info::<RefFrame>(),
        info::<RefMaterial>(),
        info::<RefEmissive>(),
        info::<RefLight>(),
    ]
}
