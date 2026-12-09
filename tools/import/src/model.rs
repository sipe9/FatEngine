//! What an importer produces: a format-neutral scene in engine conventions (D-016), written
//! out as intermediate assets by [`crate::write`].

use std::collections::BTreeMap;

use fe_cook::imported::{AlphaMode, ImageInfo, MeshData, TextureSlot, TextureUsage};

/// The result of importing one source file.
#[derive(Debug, Default)]
pub struct ImportedScene {
    pub meshes: Vec<ImportedMesh>,
    pub materials: Vec<ImportedMaterial>,
    pub textures: Vec<ImportedTexture>,
    /// Parents come before their children. Empty for an image import.
    pub nodes: Vec<ImportedNode>,
    /// Problems the import worked around (shown to the user).
    pub warnings: Vec<String>,
    /// Plain information, e.g. image files next to the source that nothing uses.
    pub notes: Vec<String>,
}

#[derive(Debug)]
pub struct ImportedMesh {
    pub name: String,
    pub data: MeshData,
    pub submeshes: Vec<ImportedSubmesh>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportedSubmesh {
    /// Index into [`ImportedScene::materials`].
    pub material: usize,
    pub first_index: u32,
    pub index_count: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportedMaterial {
    /// The material slot name in the source (reimport remaps by it).
    pub name: String,
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    /// Not lit: the base colour as it is (glTF `KHR_materials_unlit`).
    pub unlit: bool,
    /// Slot → (index into [`ImportedScene::textures`], texture coordinate set).
    pub textures: BTreeMap<TextureSlot, (usize, u32)>,
}

impl ImportedMaterial {
    /// A neutral, fully rough dielectric.
    pub fn named(name: &str) -> ImportedMaterial {
        ImportedMaterial {
            name: name.to_owned(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            unlit: false,
            textures: BTreeMap::new(),
        }
    }
}

#[derive(Debug)]
pub struct ImportedTexture {
    pub name: String,
    /// Where the image came from, for messages: a path relative to the source file, or a
    /// description of embedded data.
    pub origin: String,
    pub bytes: Vec<u8>,
    pub info: ImageInfo,
    pub usage: TextureUsage,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportedNode {
    pub name: String,
    pub parent: Option<usize>,
    pub translation: [f32; 3],
    /// `[x, y, z, w]`.
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    /// Index into [`ImportedScene::meshes`].
    pub mesh: Option<usize>,
}

/// `name` made unique among the names `used` so far (`name`, `name_2`, ...); empty names
/// become `Unnamed`. Asset and node names come from these, so they must not collide.
pub(crate) fn unique_name(used: &mut BTreeMap<String, u32>, name: &str) -> String {
    let name = if name.is_empty() { "Unnamed" } else { name };
    let count = used.entry(name.to_owned()).or_insert(0);
    *count += 1;
    if *count == 1 {
        name.to_owned()
    } else {
        format!("{name}_{count}")
    }
}
