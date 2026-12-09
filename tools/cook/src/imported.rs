//! Intermediate formats written by importers (asset-pipeline.md: import): meshes (`.fmesh` +
//! bulk), materials (`.fmat`), textures (`.ftex` + the source image as bulk) and scenes
//! (`.fscene`). Canonical JSON like every intermediate file (D-008); references are
//! [`AssetRef`]s, so the registry finds them and renames never break them.
//!
//! Conventions (D-016): right-handed, Y up, metres, −Z forward, counter-clockwise front faces;
//! texture coordinates have their origin at the top left of the image. Importers convert.

use std::collections::BTreeMap;
use std::path::Path;

use fe_asset::{AssetRef, Guid};
use fe_reflect::Reflect;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::CookError;
use crate::bulk::BulkRef;

/// Intermediate mesh file extension.
pub const MESH_EXTENSION: &str = "fmesh";
/// Intermediate material file extension.
pub const MATERIAL_EXTENSION: &str = "fmat";
/// Material instance file extension (D-031: a parent material and overrides).
pub const MATERIAL_INSTANCE_EXTENSION: &str = "fmi";
/// Intermediate texture file extension.
pub const TEXTURE_EXTENSION: &str = "ftex";
/// Intermediate scene file extension.
pub const SCENE_EXTENSION: &str = "fscene";
/// Every extension of this module, for the registry and the canonical-format check.
pub const EXTENSIONS: [&str; 5] = [
    MESH_EXTENSION,
    MATERIAL_EXTENSION,
    MATERIAL_INSTANCE_EXTENSION,
    TEXTURE_EXTENSION,
    SCENE_EXTENSION,
];

/// Current schema version of every format in this module.
pub const SCHEMA_VERSION: u32 = 1;

/// Marker types for [`AssetRef`].
#[derive(Debug)]
pub enum Mesh {}
#[derive(Debug)]
pub enum Material {}
#[derive(Debug)]
pub enum Texture {}
/// A scene (`fe.scene`): what a map places.
#[derive(Debug)]
pub enum Scene {}

impl fe_reflect::AssetKind for Mesh {
    const NAME: &'static str = "mesh";
}
impl fe_reflect::AssetKind for Material {
    const NAME: &'static str = "material";
}
impl fe_reflect::AssetKind for Texture {
    const NAME: &'static str = "texture";
}
impl fe_reflect::AssetKind for Scene {
    const NAME: &'static str = "scene";
}

// ---------------------------------------------------------------------------------------------
// Mesh

/// `format` of mesh files.
pub const MESH_FORMAT: &str = "fe.mesh";

/// An intermediate mesh: one vertex buffer and one index buffer (in the bulk sidecar) drawn as
/// a submesh per material slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct MeshSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    pub vertex_count: u32,
    pub index_count: u32,
    pub bounds: Bounds,
    /// Vertex attributes, each a tightly packed array in the bulk sidecar.
    pub streams: Vec<Stream>,
    /// Byte offset of the `u32` triangle-list indices in the bulk sidecar.
    pub index_offset: u64,
    pub submeshes: Vec<Submesh>,
    /// Cook the mesh as virtual geometry (M4): a cluster-LOD DAG in the cooked mesh, whose
    /// regular streams then hold the proxy mesh.
    #[serde(default, skip_serializing_if = "is_false")]
    pub virtual_geometry: bool,
    /// Exactly one sidecar: the vertex and index data.
    pub bulk: Vec<BulkRef>,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

/// A material's coat roughness when its file has none.
pub const DEFAULT_COAT_ROUGHNESS: f32 = 0.1;

fn default_coat_roughness() -> f32 {
    DEFAULT_COAT_ROUGHNESS
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
fn is_default_coat_roughness(value: &f32) -> bool {
    *value == DEFAULT_COAT_ROUGHNESS
}

/// Axis-aligned bounds of the positions, in metres.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    #[reflect(unit = "m")]
    pub min: [f32; 3],
    #[reflect(unit = "m")]
    pub max: [f32; 3],
}

/// One vertex attribute array.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct Stream {
    pub attribute: Attribute,
    /// Byte offset in the bulk sidecar (16-byte aligned).
    pub offset: u64,
}

/// Vertex attributes and their (fixed) element formats.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Reflect,
)]
#[serde(rename_all = "snake_case")]
pub enum Attribute {
    /// `f32 x3`, metres.
    Position,
    /// `f32 x3`, unit length.
    Normal,
    /// `f32 x4`: unit tangent and bitangent sign (MikkTSpace).
    Tangent,
    /// `f32 x2`, origin top left.
    Uv0,
    /// `f32 x2`, origin top left.
    Uv1,
    /// `f32 x4`, linear RGBA.
    Color,
}

impl Attribute {
    /// `f32` components per vertex.
    pub const fn components(self) -> usize {
        match self {
            Attribute::Position | Attribute::Normal => 3,
            Attribute::Tangent | Attribute::Color => 4,
            Attribute::Uv0 | Attribute::Uv1 => 2,
        }
    }
}

/// A range of the index buffer drawn with one material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct Submesh {
    /// Material slot name in the source file (reimport remaps materials by it).
    pub slot: String,
    pub material: AssetRef<Material>,
    pub first_index: u32,
    pub index_count: u32,
}

/// Decoded mesh data (what the bulk sidecar holds).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MeshData {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Option<Vec<[f32; 4]>>,
    pub uv0: Option<Vec<[f32; 2]>>,
    pub uv1: Option<Vec<[f32; 2]>>,
    pub colors: Option<Vec<[f32; 4]>>,
    pub indices: Vec<u32>,
}

const STREAM_ALIGN: usize = 16;

fn pad_to_alignment(bytes: &mut Vec<u8>) {
    while !bytes.len().is_multiple_of(STREAM_ALIGN) {
        bytes.push(0);
    }
}

fn push_floats(bytes: &mut Vec<u8>, values: impl Iterator<Item = f32>) {
    for v in values {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
}

impl MeshData {
    /// The attributes present, in stream order.
    pub fn attributes(&self) -> Vec<Attribute> {
        let mut list = vec![Attribute::Position, Attribute::Normal];
        if self.tangents.is_some() {
            list.push(Attribute::Tangent);
        }
        if self.uv0.is_some() {
            list.push(Attribute::Uv0);
        }
        if self.uv1.is_some() {
            list.push(Attribute::Uv1);
        }
        if self.colors.is_some() {
            list.push(Attribute::Color);
        }
        list
    }

    /// Bounds of the positions (zero bounds for an empty mesh).
    pub fn bounds(&self) -> Bounds {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in &self.positions {
            for axis in 0..3 {
                min[axis] = min[axis].min(p[axis]);
                max[axis] = max[axis].max(p[axis]);
            }
        }
        if self.positions.is_empty() {
            return Bounds {
                min: [0.0; 3],
                max: [0.0; 3],
            };
        }
        Bounds { min, max }
    }

    /// The bulk sidecar bytes and the stream layout: each attribute array, then the indices,
    /// little-endian, each starting at a 16-byte boundary.
    pub fn encode(&self) -> (Vec<u8>, Vec<Stream>, u64) {
        let mut bytes = Vec::new();
        let mut streams = Vec::new();
        for attribute in self.attributes() {
            pad_to_alignment(&mut bytes);
            streams.push(Stream {
                attribute,
                offset: bytes.len() as u64,
            });
            match attribute {
                Attribute::Position => {
                    push_floats(&mut bytes, self.positions.iter().flatten().copied());
                }
                Attribute::Normal => {
                    push_floats(&mut bytes, self.normals.iter().flatten().copied())
                }
                Attribute::Tangent => push_floats(
                    &mut bytes,
                    self.tangents.iter().flatten().flatten().copied(),
                ),
                Attribute::Uv0 => {
                    push_floats(&mut bytes, self.uv0.iter().flatten().flatten().copied());
                }
                Attribute::Uv1 => {
                    push_floats(&mut bytes, self.uv1.iter().flatten().flatten().copied());
                }
                Attribute::Color => {
                    push_floats(&mut bytes, self.colors.iter().flatten().flatten().copied());
                }
            }
        }
        pad_to_alignment(&mut bytes);
        let index_offset = bytes.len() as u64;
        for i in &self.indices {
            bytes.extend_from_slice(&i.to_le_bytes());
        }
        (bytes, streams, index_offset)
    }
}

fn read_floats<const N: usize>(
    bytes: &[u8],
    offset: u64,
    count: usize,
) -> Result<Vec<[f32; N]>, String> {
    let start = usize::try_from(offset).map_err(|_| "stream offset out of range".to_owned())?;
    let len = count * N * 4;
    let data = bytes
        .get(start..start + len)
        .ok_or_else(|| format!("stream at {offset} runs past the end of the sidecar"))?;
    Ok(data
        .as_chunks::<4>()
        .0
        .as_chunks::<N>()
        .0
        .iter()
        .map(|c| c.map(f32::from_le_bytes))
        .collect())
}

impl MeshSource {
    /// Decodes and validates the bulk sidecar against this header.
    pub fn decode(&self, bytes: &[u8]) -> Result<MeshData, String> {
        let count = self.vertex_count as usize;
        let mut data = MeshData::default();
        for stream in &self.streams {
            match stream.attribute {
                Attribute::Position => data.positions = read_floats(bytes, stream.offset, count)?,
                Attribute::Normal => data.normals = read_floats(bytes, stream.offset, count)?,
                Attribute::Tangent => {
                    data.tangents = Some(read_floats(bytes, stream.offset, count)?);
                }
                Attribute::Uv0 => data.uv0 = Some(read_floats(bytes, stream.offset, count)?),
                Attribute::Uv1 => data.uv1 = Some(read_floats(bytes, stream.offset, count)?),
                Attribute::Color => data.colors = Some(read_floats(bytes, stream.offset, count)?),
            }
        }
        let start = usize::try_from(self.index_offset).map_err(|_| "bad index offset")?;
        let len = self.index_count as usize * 4;
        let index_bytes = bytes
            .get(start..start + len)
            .ok_or("indices run past the end of the sidecar")?;
        data.indices = index_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        if let Some(bad) = data.indices.iter().find(|i| **i >= self.vertex_count) {
            return Err(format!(
                "index {bad} is out of range ({} vertices)",
                self.vertex_count
            ));
        }
        Ok(data)
    }

    /// Checks the header (the sidecar is checked by [`MeshSource::decode`]).
    pub fn validate(&self) -> Result<(), String> {
        check_header(&self.format, MESH_FORMAT, self.schema_version)?;
        if self.vertex_count == 0 || self.index_count == 0 {
            return Err("a mesh needs vertices and triangles".into());
        }
        if !self.index_count.is_multiple_of(3) {
            return Err("index count is not a multiple of 3 (triangle list)".into());
        }
        let has = |a| self.streams.iter().any(|s| s.attribute == a);
        if !has(Attribute::Position) || !has(Attribute::Normal) {
            return Err("position and normal streams are required".into());
        }
        if self.bulk.len() != 1 {
            return Err("a mesh has exactly one bulk sidecar".into());
        }
        if self.submeshes.is_empty() {
            return Err("a mesh needs at least one submesh".into());
        }
        for s in &self.submeshes {
            if !s.first_index.is_multiple_of(3)
                || !s.index_count.is_multiple_of(3)
                || s.index_count == 0
            {
                return Err(format!(
                    "submesh '{}' is not a whole triangle range",
                    s.slot
                ));
            }
            if u64::from(s.first_index) + u64::from(s.index_count) > u64::from(self.index_count) {
                return Err(format!("submesh '{}' runs past the index buffer", s.slot));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Material

/// `format` of material files.
pub const MATERIAL_FORMAT: &str = "fe.material";

/// An intermediate material: metallic-roughness PBR (glTF 2.0 semantics), plus an optional
/// specular color and height map for content authored that way. A factor multiplies its
/// texture where both are present.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct MaterialSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    /// Linear RGBA.
    #[reflect(min = 0.0, max = 1.0, widget = "color")]
    pub base_color: [f32; 4],
    #[reflect(min = 0.0, max = 1.0)]
    pub metallic: f32,
    #[reflect(min = 0.0, max = 1.0)]
    pub roughness: f32,
    /// Linear RGB.
    #[reflect(min = 0.0, widget = "color")]
    pub emissive: [f32; 3],
    /// How the material is shaded (D-031): `standard` (lit) or `unlit` (the base colour and
    /// emissive as they are). Absent: `standard`.
    #[serde(default, skip_serializing_if = "ShadingModel::is_standard")]
    pub shading: ShadingModel,
    /// The standard model's clear coat (D-031): a smooth dielectric layer over the base (IOR
    /// 1.5), its weight (0: none) and roughness. Absent: no coat.
    #[serde(default, skip_serializing_if = "is_zero")]
    #[reflect(min = 0.0, max = 1.0)]
    pub coat: f32,
    #[serde(
        default = "default_coat_roughness",
        skip_serializing_if = "is_default_coat_roughness"
    )]
    #[reflect(min = 0.0, max = 1.0)]
    pub coat_roughness: f32,
    pub alpha_mode: AlphaMode,
    /// Alpha below this is discarded (`alpha_mode: mask`).
    #[reflect(min = 0.0, max = 1.0)]
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    pub textures: BTreeMap<TextureSlot, TextureBinding>,
    /// Layers over the material's own values and textures (D-031), bottom to top. A material
    /// with layers is baked when cooked: the stack becomes textures on UV set 0, which the
    /// cooked material samples in place of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<MaterialLayer>,
    /// Width and height of the baked textures (1 to 4096). Absent: the largest texture the
    /// stack reads, times how often its layer tiles it, at most 4096; 4 if it reads none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bake_size: Option<[u32; 2]>,
    /// Bake into virtual textures (streamed in tiles as the view needs them): the size must
    /// be square, a power of two and at least 256; by default the largest side the stack reads,
    /// rounded up to one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bake_virtual: bool,
    /// Where the stack becomes textures (D-031 slice 4): baked when cooked, or composed at
    /// runtime into virtual texture tiles as views need them.
    #[serde(default, skip_serializing_if = "ComposeMode::is_auto")]
    pub compose: ComposeMode,
}

/// Largest baked texture side.
pub const MAX_BAKE_SIZE: u32 = 4096;

/// Where a material's layer stack becomes textures (D-031, materials.md "The texture part").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum ComposeMode {
    /// Cooked when cooked (`bake_size` at most 4096); the editor will compose it so edits
    /// are live.
    #[default]
    Auto,
    /// Baked into textures when cooked.
    Cooked,
    /// Composed at runtime: its tiles are made on the GPU as views need them, and nothing is
    /// baked. The size (`bake_size`, square and a power of two, else the largest side the
    /// stack reads, rounded up) is the composed virtual texture's.
    Composed,
}

impl ComposeMode {
    pub fn is_auto(&self) -> bool {
        *self == ComposeMode::Auto
    }
}

/// A layer of a material's stack (D-031): where its values come from, where it shows and how
/// it meets the layers below.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct MaterialLayer {
    pub name: String,
    pub source: LayerSource,
    /// Where the layer shows, as mask inputs combined in order onto a mask that starts at 1.
    /// Empty: everywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mask: Vec<LayerMask>,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    #[reflect(min = 0.0, max = 1.0)]
    pub opacity: f32,
    #[serde(default, skip_serializing_if = "LayerBlends::is_default")]
    pub blend: LayerBlends,
}

/// Where a layer's values come from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum LayerSource {
    /// The same values everywhere.
    Fill {
        /// Linear RGBA; alpha can mask the layer (`source_alpha`).
        #[reflect(min = 0.0, max = 1.0, widget = "color")]
        base_color: [f32; 4],
        #[reflect(min = 0.0, max = 1.0)]
        metallic: f32,
        #[reflect(min = 0.0, max = 1.0)]
        roughness: f32,
        #[serde(default = "one", skip_serializing_if = "is_one")]
        #[reflect(min = 0.0, max = 1.0)]
        occlusion: f32,
        /// Linear RGB.
        #[serde(default, skip_serializing_if = "is_black")]
        #[reflect(min = 0.0, widget = "color")]
        emissive: [f32; 3],
        /// What height blends compare (0 to 1).
        #[serde(default, skip_serializing_if = "is_zero")]
        #[reflect(min = 0.0, max = 1.0)]
        height: f32,
    },
    /// Factors times textures, like a material's own values and textures, tiled by `uv_scale`.
    TextureSet {
        #[reflect(min = 0.0, max = 1.0, widget = "color")]
        base_color: [f32; 4],
        #[reflect(min = 0.0, max = 1.0)]
        metallic: f32,
        #[reflect(min = 0.0, max = 1.0)]
        roughness: f32,
        #[serde(default, skip_serializing_if = "is_black")]
        #[reflect(min = 0.0, widget = "color")]
        emissive: [f32; 3],
        /// Scales the height texture (what height blends compare); without one the height
        /// is 0.
        #[serde(default = "one", skip_serializing_if = "is_one")]
        #[reflect(min = 0.0, max = 1.0)]
        height_scale: f32,
        textures: BTreeMap<TextureSlot, TextureBinding>,
        #[serde(default, skip_serializing_if = "UvTransform::is_identity")]
        transform: UvTransform,
        /// Hex tiling: blend each point from three randomly turned and shifted reads, so the
        /// repeats of a tiled texture do not show. Absent: plain tiling.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hex: Option<HexTiling>,
    },
    /// Another material's own values and textures: a calibrated preset of the engine's
    /// library (`Engine/Materials/Library`) or any material without layers (or an instance of
    /// one), tiled by `transform` and optionally hex tiled. Its base colour, metallic,
    /// roughness, emission and textures are used; its shading, coat and alpha are not.
    Material {
        material: AssetRef<Material>,
        #[serde(default, skip_serializing_if = "UvTransform::is_identity")]
        transform: UvTransform,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hex: Option<HexTiling>,
    },
}

/// Hex tiling of a texture set (after Mikkelsen 2022): each point blends three reads, one
/// per corner of the lattice triangle it falls in (`cells` lattice cells per UV unit each way,
/// 1 to 1024), each read turned (if `rotate`) and shifted by its corner's hash. Corner weights
/// are raised to `sharpness` (1 to 16): higher, narrower transitions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct HexTiling {
    #[serde(default = "default_hex_cells")]
    #[reflect(min = 1.0, max = 1024.0)]
    pub cells: [u32; 2],
    #[serde(
        default = "default_sharpness",
        skip_serializing_if = "is_default_sharpness"
    )]
    #[reflect(min = 1.0, max = 16.0)]
    pub sharpness: u32,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub rotate: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub seed: u32,
}

/// Largest hex-tiling cell count and sharpness.
pub const MAX_HEX_CELLS: u32 = 1024;
pub const MAX_HEX_SHARPNESS: u32 = 16;

fn default_hex_cells() -> [u32; 2] {
    [4, 4]
}

fn default_sharpness() -> u32 {
    4
}

fn is_default_sharpness(value: &u32) -> bool {
    *value == 4
}

fn yes() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// Tiling of a layer's textures: they are read at `uv × scale + offset`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct UvTransform {
    pub scale: [f32; 2],
    pub offset: [f32; 2],
}

impl Default for UvTransform {
    fn default() -> UvTransform {
        UvTransform {
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
        }
    }
}

impl UvTransform {
    pub fn is_identity(&self) -> bool {
        *self == UvTransform::default()
    }
}

/// One input of a layer's mask and how it combines with the mask so far.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum LayerMask {
    /// A channel of a (linear) texture, optionally inverted, then remapped so that
    /// `range[0]` and below give 0 and `range[1]` and above give 1 (equal: a hard threshold).
    Texture {
        texture: AssetRef<Texture>,
        #[serde(default, skip_serializing_if = "MaskChannel::is_r")]
        channel: MaskChannel,
        #[serde(default, skip_serializing_if = "is_false")]
        invert: bool,
        #[serde(default = "unit_range", skip_serializing_if = "is_unit_range")]
        #[reflect(min = 0.0, max = 1.0)]
        range: [f32; 2],
        #[serde(default, skip_serializing_if = "UvTransform::is_identity")]
        transform: UvTransform,
        #[serde(default, skip_serializing_if = "MaskCombine::is_multiply")]
        combine: MaskCombine,
    },
    /// The alpha of the layer's own base colour.
    SourceAlpha {
        #[serde(default, skip_serializing_if = "MaskCombine::is_multiply")]
        combine: MaskCombine,
    },
    /// The same value everywhere.
    Constant {
        #[reflect(min = 0.0, max = 1.0)]
        value: f32,
        #[serde(default, skip_serializing_if = "MaskCombine::is_multiply")]
        combine: MaskCombine,
    },
    /// Procedural noise that tiles once per UV unit, `period` cells across (1 to 1024 each
    /// way), with `octaves` (1 to 8) of finer detail at double the frequency and `gain` times
    /// the amplitude each; inverted and remapped by `range` as a texture is.
    Noise {
        #[serde(default, skip_serializing_if = "NoiseType::is_gradient")]
        kind: NoiseType,
        #[serde(default = "default_noise_period")]
        #[reflect(min = 1.0, max = 1024.0)]
        period: [u32; 2],
        #[serde(default = "default_octaves", skip_serializing_if = "is_one_octave")]
        #[reflect(min = 1.0, max = 8.0)]
        octaves: u32,
        #[serde(default = "default_gain", skip_serializing_if = "is_default_gain")]
        #[reflect(min = 0.0, max = 1.0)]
        gain: f32,
        #[serde(default, skip_serializing_if = "is_zero_u32")]
        seed: u32,
        #[serde(default, skip_serializing_if = "is_false")]
        invert: bool,
        #[serde(default = "unit_range", skip_serializing_if = "is_unit_range")]
        #[reflect(min = 0.0, max = 1.0)]
        range: [f32; 2],
        #[serde(default, skip_serializing_if = "MaskCombine::is_multiply")]
        combine: MaskCombine,
    },
    /// Where the layer stands above the stack below it: ½ where the layer's height plus
    /// `offset` (-1 to 1) equals the height below, reaching 1 (or 0) over `0.5 / contrast` of
    /// height above (or below) it.
    HeightBlend {
        #[serde(
            default = "default_contrast",
            skip_serializing_if = "is_default_contrast"
        )]
        #[reflect(min = 0.0, max = 1000.0)]
        contrast: f32,
        #[serde(default, skip_serializing_if = "is_zero")]
        #[reflect(min = -1.0, max = 1.0)]
        offset: f32,
        #[serde(default, skip_serializing_if = "MaskCombine::is_multiply")]
        combine: MaskCombine,
    },
}

/// What kind of noise a noise mask is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum NoiseType {
    /// Smooth gradient (Perlin-style) noise.
    #[default]
    Gradient,
    /// Random values, smoothly interpolated: blotchier than gradient noise.
    Value,
    /// The distance to the nearest of scattered points (Worley): cells, 0 at each point.
    Cellular,
}

impl NoiseType {
    pub fn is_gradient(&self) -> bool {
        *self == NoiseType::Gradient
    }
}

/// Largest noise period and octave count.
pub const MAX_NOISE_PERIOD: u32 = 1024;
pub const MAX_NOISE_OCTAVES: u32 = 8;

fn default_noise_period() -> [u32; 2] {
    [4, 4]
}

fn default_octaves() -> u32 {
    1
}

fn is_one_octave(value: &u32) -> bool {
    *value == 1
}

fn default_gain() -> f32 {
    0.5
}

fn is_default_gain(value: &f32) -> bool {
    *value == 0.5
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn default_contrast() -> f32 {
    8.0
}

fn is_default_contrast(value: &f32) -> bool {
    *value == 8.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum MaskChannel {
    #[default]
    R,
    G,
    B,
    A,
}

impl MaskChannel {
    pub fn is_r(&self) -> bool {
        *self == MaskChannel::R
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum MaskCombine {
    #[default]
    Multiply,
    Add,
    Subtract,
    Max,
    Min,
}

impl MaskCombine {
    pub fn is_multiply(&self) -> bool {
        *self == MaskCombine::Multiply
    }
}

/// How a layer meets the layers below, per channel. Base colour blends RGB (alpha stays the
/// material's own).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct LayerBlends {
    #[serde(default, skip_serializing_if = "BlendMode::is_normal")]
    pub base_color: BlendMode,
    #[serde(default, skip_serializing_if = "BlendMode::is_normal")]
    pub metallic: BlendMode,
    #[serde(default, skip_serializing_if = "BlendMode::is_normal")]
    pub roughness: BlendMode,
    #[serde(default, skip_serializing_if = "BlendMode::is_normal")]
    pub occlusion: BlendMode,
    #[serde(default, skip_serializing_if = "BlendMode::is_normal")]
    pub emissive: BlendMode,
    #[serde(default, skip_serializing_if = "BlendMode::is_normal")]
    pub height: BlendMode,
    #[serde(default, skip_serializing_if = "NormalBlendMode::is_combine")]
    pub normal: NormalBlendMode,
}

impl LayerBlends {
    pub fn is_default(&self) -> bool {
        *self == LayerBlends::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    /// The layer's value.
    #[default]
    Normal,
    Multiply,
    Add,
    Subtract,
    Screen,
    Overlay,
    Darken,
    Lighten,
    /// The layer leaves the channel alone.
    PassThrough,
}

impl BlendMode {
    pub fn is_normal(&self) -> bool {
        *self == BlendMode::Normal
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum NormalBlendMode {
    /// Reoriented normal mapping: the layer's detail follows the shape below.
    #[default]
    Combine,
    /// The layer's normal replaces the one below.
    Replace,
    PassThrough,
}

impl NormalBlendMode {
    pub fn is_combine(&self) -> bool {
        *self == NormalBlendMode::Combine
    }
}

fn one() -> f32 {
    1.0
}

fn is_one(value: &f32) -> bool {
    *value == 1.0
}

fn is_black(value: &[f32; 3]) -> bool {
    *value == [0.0; 3]
}

fn unit_range() -> [f32; 2] {
    [0.0, 1.0]
}

fn is_unit_range(value: &[f32; 2]) -> bool {
    *value == [0.0, 1.0]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum ShadingModel {
    #[default]
    Standard,
    Unlit,
}

impl ShadingModel {
    pub fn is_standard(&self) -> bool {
        *self == ShadingModel::Standard
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum AlphaMode {
    Opaque,
    Mask,
    Blend,
}

/// What a texture means to a material.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Reflect,
)]
#[serde(rename_all = "snake_case")]
pub enum TextureSlot {
    /// sRGB color, alpha in A.
    BaseColor,
    /// Tangent-space normal map.
    Normal,
    /// glTF packing: roughness in G, metallic in B.
    MetallicRoughness,
    /// Roughness in R.
    Roughness,
    /// Metallic in R.
    Metallic,
    /// Ambient occlusion in R.
    Occlusion,
    /// sRGB emissive color.
    Emissive,
    /// sRGB specular color (F0).
    Specular,
    /// Height in R (parallax, displacement).
    Height,
}

impl TextureSlot {
    pub const ALL: [TextureSlot; 9] = [
        TextureSlot::BaseColor,
        TextureSlot::Normal,
        TextureSlot::MetallicRoughness,
        TextureSlot::Roughness,
        TextureSlot::Metallic,
        TextureSlot::Occlusion,
        TextureSlot::Emissive,
        TextureSlot::Specular,
        TextureSlot::Height,
    ];

    /// The name used in files and on the command line (`base_color`, `normal`, ...).
    pub fn name(self) -> &'static str {
        match self {
            TextureSlot::BaseColor => "base_color",
            TextureSlot::Normal => "normal",
            TextureSlot::MetallicRoughness => "metallic_roughness",
            TextureSlot::Roughness => "roughness",
            TextureSlot::Metallic => "metallic",
            TextureSlot::Occlusion => "occlusion",
            TextureSlot::Emissive => "emissive",
            TextureSlot::Specular => "specular",
            TextureSlot::Height => "height",
        }
    }

    pub fn from_name(name: &str) -> Option<TextureSlot> {
        TextureSlot::ALL.into_iter().find(|s| s.name() == name)
    }

    /// How a texture in this slot is sampled.
    pub fn usage(self) -> TextureUsage {
        match self {
            TextureSlot::BaseColor | TextureSlot::Emissive | TextureSlot::Specular => {
                TextureUsage::Color
            }
            TextureSlot::Normal => TextureUsage::Normal,
            _ => TextureUsage::Linear,
        }
    }
}

/// A texture used by a material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct TextureBinding {
    pub texture: AssetRef<Texture>,
    /// Texture coordinate set (0 or 1).
    #[reflect(min = 0, max = 1)]
    pub uv: u32,
}

impl MaterialSource {
    pub fn validate(&self) -> Result<(), String> {
        check_header(&self.format, MATERIAL_FORMAT, self.schema_version)?;
        let unit = |name: &str, v: f32| {
            if (0.0..=1.0).contains(&v) {
                Ok(())
            } else {
                Err(format!("{name} must be in [0, 1], is {v}"))
            }
        };
        for v in self.base_color {
            unit("base_color", v)?;
        }
        unit("metallic", self.metallic)?;
        unit("roughness", self.roughness)?;
        unit("alpha_cutoff", self.alpha_cutoff)?;
        unit("coat", self.coat)?;
        unit("coat_roughness", self.coat_roughness)?;
        if self.emissive.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return Err("emissive must be finite and non-negative".into());
        }
        if self.textures.values().any(|b| b.uv > 1) {
            return Err("texture coordinate sets are 0 and 1".into());
        }
        if let Some([w, h]) = self.bake_size
            && !((1..=MAX_BAKE_SIZE).contains(&w) && (1..=MAX_BAKE_SIZE).contains(&h))
        {
            return Err(format!(
                "bake_size must be 1 to {MAX_BAKE_SIZE} on each side, is {w}x{h}"
            ));
        }
        if !self.compose.is_auto() && self.layers.is_empty() {
            return Err("compose is for materials with layers".into());
        }
        if self.compose == ComposeMode::Composed {
            if self.bake_virtual {
                return Err("bake_virtual is for baked stacks, not composed ones".into());
            }
            if let Some([w, h]) = self.bake_size
                && (w != h || !w.is_power_of_two())
            {
                return Err(format!(
                    "a composed stack must be square and a power of two, bake_size is {w}x{h}"
                ));
            }
        }
        if self.bake_virtual {
            if self.layers.is_empty() {
                return Err("bake_virtual is for materials with layers".into());
            }
            if let Some([w, h]) = self.bake_size
                && !fe_asset::texture::can_be_virtual(w, h)
            {
                return Err(format!(
                    "a virtual bake must be square, a power of two and at least {} texels \
                     across, bake_size is {w}x{h}",
                    fe_asset::texture::MIN_VIRTUAL_SIZE
                ));
            }
        }
        if !self.layers.is_empty() {
            let baked_slot = |where_: &str, slot: TextureSlot, binding: &TextureBinding| {
                if slot == TextureSlot::Specular {
                    return Err(format!(
                        "{where_}: {} textures are not baked into layer stacks yet",
                        slot.name()
                    ));
                }
                if binding.uv != 0 {
                    return Err(format!(
                        "{where_}: a material with layers is baked on texture coordinate set 0, \
                         its {} texture uses set {}",
                        slot.name(),
                        binding.uv
                    ));
                }
                Ok(())
            };
            for (&slot, binding) in &self.textures {
                baked_slot("the material", slot, binding)?;
            }
            for layer in &self.layers {
                let at = |what: &str| format!("layer '{}': {what}", layer.name);
                let unit = |name: &str, v: f32| unit(&at(name), v);
                unit("opacity", layer.opacity)?;
                let check_hex = |hex: &Option<HexTiling>| {
                    let Some(hex) = hex else {
                        return Ok(());
                    };
                    if hex.cells.iter().any(|c| !(1..=MAX_HEX_CELLS).contains(c)) {
                        return Err(at(&format!(
                            "hex tiling cells must be 1 to {MAX_HEX_CELLS} each way, is {:?}",
                            hex.cells
                        )));
                    }
                    if !(1..=MAX_HEX_SHARPNESS).contains(&hex.sharpness) {
                        return Err(at(&format!(
                            "hex tiling sharpness must be 1 to {MAX_HEX_SHARPNESS}, is {}",
                            hex.sharpness
                        )));
                    }
                    Ok(())
                };
                let transform = |t: &UvTransform| {
                    if t.scale.iter().chain(&t.offset).any(|v| !v.is_finite())
                        || t.scale.contains(&0.0)
                    {
                        Err(at("the transform must be finite with a non-zero scale"))
                    } else {
                        Ok(())
                    }
                };
                match &layer.source {
                    LayerSource::Fill {
                        base_color,
                        metallic,
                        roughness,
                        occlusion,
                        emissive,
                        height,
                    } => {
                        for v in base_color {
                            unit("base_color", *v)?;
                        }
                        unit("metallic", *metallic)?;
                        unit("roughness", *roughness)?;
                        unit("occlusion", *occlusion)?;
                        unit("height", *height)?;
                        if emissive.iter().any(|v| !v.is_finite() || *v < 0.0) {
                            return Err(at("emissive must be finite and non-negative"));
                        }
                    }
                    LayerSource::TextureSet {
                        base_color,
                        metallic,
                        roughness,
                        emissive,
                        height_scale,
                        textures,
                        transform: t,
                        hex,
                    } => {
                        for v in base_color {
                            unit("base_color", *v)?;
                        }
                        check_hex(hex)?;
                        unit("metallic", *metallic)?;
                        unit("roughness", *roughness)?;
                        unit("height_scale", *height_scale)?;
                        if emissive.iter().any(|v| !v.is_finite() || *v < 0.0) {
                            return Err(at("emissive must be finite and non-negative"));
                        }
                        for (&slot, binding) in textures {
                            baked_slot(&at("the source"), slot, binding)?;
                        }
                        transform(t)?;
                    }
                    LayerSource::Material {
                        material,
                        transform: t,
                        hex,
                    } => {
                        if material.guid() == self.guid {
                            return Err(at("a material cannot be its own layer's source"));
                        }
                        transform(t)?;
                        check_hex(hex)?;
                    }
                }
                for mask in &layer.mask {
                    match mask {
                        LayerMask::Texture {
                            range,
                            transform: t,
                            ..
                        } => {
                            unit("mask range", range[0])?;
                            unit("mask range", range[1])?;
                            if range[0] > range[1] {
                                return Err(at("a mask range must not run backwards"));
                            }
                            transform(t)?;
                        }
                        LayerMask::Constant { value, .. } => unit("mask value", *value)?,
                        LayerMask::SourceAlpha { .. } => {}
                        LayerMask::Noise {
                            period,
                            octaves,
                            gain,
                            range,
                            ..
                        } => {
                            if period.iter().any(|p| !(1..=MAX_NOISE_PERIOD).contains(p)) {
                                return Err(at(&format!(
                                    "a noise period must be 1 to {MAX_NOISE_PERIOD} each way, is \
                                     {period:?}"
                                )));
                            }
                            if !(1..=MAX_NOISE_OCTAVES).contains(octaves) {
                                return Err(at(&format!(
                                    "noise octaves must be 1 to {MAX_NOISE_OCTAVES}, is {octaves}"
                                )));
                            }
                            unit("noise gain", *gain)?;
                            unit("mask range", range[0])?;
                            unit("mask range", range[1])?;
                            if range[0] > range[1] {
                                return Err(at("a mask range must not run backwards"));
                            }
                        }
                        LayerMask::HeightBlend {
                            contrast, offset, ..
                        } => {
                            if !(contrast.is_finite() && *contrast > 0.0 && *contrast <= 1000.0) {
                                return Err(at(
                                    "a height blend's contrast must be above 0, at most 1000",
                                ));
                            }
                            if !(-1.0..=1.0).contains(offset) {
                                return Err(at("a height blend's offset must be in [-1, 1]"));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Material instance

/// `format` of material instance files.
pub const MATERIAL_INSTANCE_FORMAT: &str = "fe.material_instance";

/// A material instance (D-031, materials.md): a parent material (`.fmat`) with some of its
/// values overridden. An instance of an instance names that instance's parent and copies its
/// overrides, as runtime instances do. Fields left out keep the parent's value, so an edit of
/// the parent reaches every instance. It cooks to a plain material, and anything that takes a
/// material takes an instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct MaterialInstanceSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    pub parent: AssetRef<Material>,
    /// Linear RGBA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 1.0, widget = "color")]
    pub base_color: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 1.0)]
    pub metallic: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 1.0)]
    pub roughness: Option<f32>,
    /// Linear RGB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, widget = "color")]
    pub emissive: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 1.0)]
    pub coat: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[reflect(min = 0.0, max = 1.0)]
    pub coat_roughness: Option<f32>,
    /// Textures that replace the parent's, by slot; `null` removes the parent's texture.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub textures: BTreeMap<TextureSlot, Option<TextureBinding>>,
}

impl MaterialInstanceSource {
    /// An instance of `parent` overriding nothing.
    pub fn new(guid: Guid, name: &str, parent: Guid) -> MaterialInstanceSource {
        MaterialInstanceSource {
            format: MATERIAL_INSTANCE_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid,
            name: name.to_owned(),
            parent: AssetRef::new(parent),
            base_color: None,
            metallic: None,
            roughness: None,
            emissive: None,
            coat: None,
            coat_roughness: None,
            textures: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        check_header(&self.format, MATERIAL_INSTANCE_FORMAT, self.schema_version)?;
        if self.parent.guid() == self.guid {
            return Err("a material instance cannot be its own parent".into());
        }
        // The overrides must make a valid material on any valid parent.
        self.apply(&MaterialSource {
            format: MATERIAL_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: self.guid,
            name: self.name.clone(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            shading: ShadingModel::Standard,
            coat: 0.0,
            coat_roughness: crate::imported::DEFAULT_COAT_ROUGHNESS,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            textures: BTreeMap::new(),
            layers: Vec::new(),
            bake_size: None,
            bake_virtual: false,
            compose: Default::default(),
        })
        .validate()
    }

    /// The material this instance cooks to: `parent` (already flattened) with the overrides,
    /// under this instance's GUID and name.
    pub fn apply(&self, parent: &MaterialSource) -> MaterialSource {
        let mut m = parent.clone();
        m.guid = self.guid;
        m.name = self.name.clone();
        if let Some(v) = self.base_color {
            m.base_color = v;
        }
        if let Some(v) = self.metallic {
            m.metallic = v;
        }
        if let Some(v) = self.roughness {
            m.roughness = v;
        }
        if let Some(v) = self.emissive {
            m.emissive = v;
        }
        if let Some(v) = self.coat {
            m.coat = v;
        }
        if let Some(v) = self.coat_roughness {
            m.coat_roughness = v;
        }
        for (&slot, binding) in &self.textures {
            match binding {
                Some(b) => {
                    m.textures.insert(slot, b.clone());
                }
                None => {
                    m.textures.remove(&slot);
                }
            }
        }
        m
    }
}

// ---------------------------------------------------------------------------------------------
// Texture

/// `format` of texture files.
pub const TEXTURE_FORMAT: &str = "fe.texture";

/// An intermediate texture: the source image, unchanged, as its bulk sidecar, and the settings
/// the texture processor (M3.3) cooks it with. Reimport keeps the settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct TextureSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    pub image: ImageInfo,
    pub settings: TextureSettings,
    /// Exactly one sidecar: the image file.
    pub bulk: Vec<BulkRef>,
}

/// What the source image is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct ImageInfo {
    pub container: ImageContainer,
    pub width: u32,
    pub height: u32,
    /// 1 (gray), 2 (gray + alpha), 3 (RGB) or 4 (RGBA).
    #[reflect(min = 1, max = 4)]
    pub channels: u8,
    /// Bits per channel.
    pub bits: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum ImageContainer {
    Png,
    Jpeg,
    Tga,
}

impl ImageContainer {
    /// File extension of the sidecar.
    pub fn extension(self) -> &'static str {
        match self {
            ImageContainer::Png => "png",
            ImageContainer::Jpeg => "jpg",
            ImageContainer::Tga => "tga",
        }
    }
}

/// How the texture is cooked. User-editable; reimport keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct TextureSettings {
    pub usage: TextureUsage,
    pub srgb: bool,
    pub mips: bool,
    /// Normal maps: which way green points. `up` is the glTF / OpenGL convention the engine
    /// uses; `down` (DirectX-style) maps are flipped when cooked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_green: Option<NormalGreen>,
    /// Cook as a virtual texture (M5): tiles streamed on demand. The image must be square, a
    /// power of two and at least 256 texels across.
    #[serde(default, skip_serializing_if = "is_false")]
    pub virtual_texture: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum TextureUsage {
    /// Color data (sRGB by default).
    Color,
    /// Tangent-space normals.
    Normal,
    /// Linear data: roughness, metallic, occlusion, height, masks.
    Linear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum NormalGreen {
    Up,
    Down,
}

impl TextureSettings {
    /// The defaults for a usage.
    pub fn for_usage(usage: TextureUsage) -> TextureSettings {
        TextureSettings {
            usage,
            srgb: usage == TextureUsage::Color,
            mips: true,
            normal_green: (usage == TextureUsage::Normal).then_some(NormalGreen::Up),
            virtual_texture: false,
        }
    }
}

impl TextureSource {
    pub fn validate(&self) -> Result<(), String> {
        check_header(&self.format, TEXTURE_FORMAT, self.schema_version)?;
        let i = &self.image;
        if i.width == 0 || i.height == 0 {
            return Err("image has no pixels".into());
        }
        if !(1..=4).contains(&i.channels) || !matches!(i.bits, 8 | 16) {
            return Err(format!(
                "unsupported pixel format: {} channels of {} bits",
                i.channels, i.bits
            ));
        }
        if self.bulk.len() != 1 {
            return Err("a texture has exactly one bulk sidecar (the image)".into());
        }
        if self.settings.srgb && self.settings.usage != TextureUsage::Color {
            return Err("only color textures can be sRGB".into());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Scene

/// `format` of scene files.
pub const SCENE_FORMAT: &str = "fe.scene";

/// An intermediate scene: a node hierarchy placing meshes (a mesh may be placed many times).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct SceneSource {
    pub format: String,
    pub schema_version: u32,
    pub guid: Guid,
    pub name: String,
    pub nodes: Vec<SceneNode>,
}

/// A node; parents come before their children.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct SceneNode {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u32>,
    #[reflect(unit = "m")]
    pub translation: [f32; 3],
    /// Unit quaternion, `[x, y, z, w]`.
    #[reflect(widget = "quaternion")]
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh: Option<AssetRef<Mesh>>,
}

impl SceneSource {
    pub fn validate(&self) -> Result<(), String> {
        check_header(&self.format, SCENE_FORMAT, self.schema_version)?;
        for (index, node) in self.nodes.iter().enumerate() {
            if node.parent.is_some_and(|p| p as usize >= index) {
                return Err(format!("node '{}' comes before its parent", node.name));
            }
            let len: f32 = node.rotation.iter().map(|v| v * v).sum::<f32>().sqrt();
            if (len - 1.0).abs() > 1e-3 {
                return Err(format!(
                    "node '{}' rotation is not a unit quaternion",
                    node.name
                ));
            }
            let finite = node
                .translation
                .iter()
                .chain(&node.scale)
                .all(|v| v.is_finite());
            if !finite {
                return Err(format!("node '{}' transform is not finite", node.name));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Shared

fn check_header(format: &str, expected: &str, schema_version: u32) -> Result<(), String> {
    if format != expected {
        return Err(format!("format is '{format}', expected '{expected}'"));
    }
    if schema_version != SCHEMA_VERSION {
        return Err(format!(
            "schema_version {schema_version} is not supported (this build reads {SCHEMA_VERSION})"
        ));
    }
    Ok(())
}

/// Parses an intermediate file (`path` is used for error messages).
pub fn parse<T: DeserializeOwned>(text: &str, path: &Path) -> Result<T, CookError> {
    serde_json::from_str(text).map_err(|e| CookError::Parse {
        path: path.to_path_buf(),
        error: e.to_string(),
    })
}

/// The canonical text form (D-008): 2-space indent, schema field order, trailing newline.
pub fn to_canonical_json<T: Serialize>(value: &T) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("intermediate serialization");
    text.push('\n');
    text
}

/// Re-serializes intermediate text of the format `extension` canonically (for `fe-cook format`).
pub fn canonicalize(extension: &str, text: &str, path: &Path) -> Result<String, CookError> {
    let invalid = |e: String| CookError::invalid(path, e);
    Ok(match extension {
        MESH_EXTENSION => {
            let v: MeshSource = parse(text, path)?;
            v.validate().map_err(invalid)?;
            to_canonical_json(&v)
        }
        MATERIAL_EXTENSION => {
            let v: MaterialSource = parse(text, path)?;
            v.validate().map_err(invalid)?;
            to_canonical_json(&v)
        }
        MATERIAL_INSTANCE_EXTENSION => {
            let v: MaterialInstanceSource = parse(text, path)?;
            v.validate().map_err(invalid)?;
            to_canonical_json(&v)
        }
        TEXTURE_EXTENSION => {
            let v: TextureSource = parse(text, path)?;
            v.validate().map_err(invalid)?;
            to_canonical_json(&v)
        }
        SCENE_EXTENSION => {
            let v: SceneSource = parse(text, path)?;
            v.validate().map_err(invalid)?;
            to_canonical_json(&v)
        }
        _ => return Err(invalid(format!("'{extension}' is not an imported format"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_bulk_round_trips_with_aligned_streams() {
        let data = MeshData {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            tangents: None,
            uv0: Some(vec![[0.0, 1.0], [1.0, 1.0], [0.0, 0.0]]),
            uv1: None,
            colors: None,
            indices: vec![0, 1, 2],
        };
        let (bytes, streams, index_offset) = data.encode();
        assert!(streams.iter().all(|s| s.offset.is_multiple_of(16)));
        assert_eq!(index_offset % 16, 0);
        let source = MeshSource {
            format: MESH_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(1),
            name: "Tri".into(),
            vertex_count: 3,
            index_count: 3,
            bounds: data.bounds(),
            streams,
            index_offset,
            submeshes: vec![Submesh {
                slot: "Default".into(),
                material: AssetRef::new(Guid::from_u128(2)),
                first_index: 0,
                index_count: 3,
            }],
            virtual_geometry: false,
            bulk: vec![BulkRef {
                file: "Tri.fmesh.bulk".into(),
                hash: crate::hash::ContentHash::of(&bytes),
            }],
        };
        source.validate().expect("valid");
        assert_eq!(source.decode(&bytes).expect("decode"), data);
        assert_eq!(source.bounds.max, [1.0, 1.0, 0.0]);
        // Out-of-range indices are caught.
        let mut bad = data.clone();
        bad.indices = vec![0, 1, 3];
        let (bad_bytes, ..) = bad.encode();
        assert!(source.decode(&bad_bytes).is_err());
        // Canonical text parses back to the same value.
        let text = to_canonical_json(&source);
        let back = canonicalize(MESH_EXTENSION, &text, Path::new("Tri.fmesh")).expect("parse");
        assert_eq!(back, text);
    }

    #[test]
    fn validation_rejects_bad_values() {
        let material = MaterialSource {
            format: MATERIAL_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(1),
            name: "M".into(),
            base_color: [1.0, 1.0, 1.0, 1.0],
            metallic: 0.0,
            roughness: 1.5,
            emissive: [0.0; 3],
            shading: ShadingModel::Standard,
            coat: 0.0,
            coat_roughness: crate::imported::DEFAULT_COAT_ROUGHNESS,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            textures: BTreeMap::new(),
            layers: Vec::new(),
            bake_size: None,
            bake_virtual: false,
            compose: Default::default(),
        };
        assert!(material.validate().unwrap_err().contains("roughness"));
        let scene = SceneSource {
            format: SCENE_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(1),
            name: "S".into(),
            nodes: vec![SceneNode {
                name: "A".into(),
                parent: Some(0),
                translation: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
                mesh: None,
            }],
        };
        assert!(scene.validate().unwrap_err().contains("parent"));
        let mut settings = TextureSettings::for_usage(TextureUsage::Normal);
        assert_eq!(settings.normal_green, Some(NormalGreen::Up));
        assert!(!settings.srgb);
        settings.srgb = true;
        let texture = TextureSource {
            format: TEXTURE_FORMAT.into(),
            schema_version: SCHEMA_VERSION,
            guid: Guid::from_u128(1),
            name: "T".into(),
            image: ImageInfo {
                container: ImageContainer::Png,
                width: 4,
                height: 4,
                channels: 3,
                bits: 8,
            },
            settings,
            bulk: vec![BulkRef {
                file: "T.ftex.png".into(),
                hash: crate::hash::ContentHash::of(b""),
            }],
        };
        assert!(texture.validate().unwrap_err().contains("sRGB"));
    }
}
