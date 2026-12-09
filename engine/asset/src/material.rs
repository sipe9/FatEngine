//! Runtime material (cooked form): metallic-roughness PBR parameters (glTF 2.0 semantics) and
//! the textures they sample, referenced by GUID. A factor multiplies its texture where both are
//! present.

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};

/// Cooked material file extension.
pub const COOKED_EXTENSION: &str = "cmat";
/// Cooked material magic.
pub const MAGIC: Magic = *b"FEMATL\0\0";
/// Cooked format version. Bump on any change to [`MaterialAsset`]'s layout.
pub const COOKED_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlphaMode {
    Opaque,
    /// Texels with alpha below `alpha_cutoff` are discarded.
    Mask,
    Blend,
}

/// How a material is shaded (D-031).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShadingModel {
    /// Lit: metallic-roughness PBR.
    #[default]
    Standard,
    /// Not lit: the base colour and emissive as they are (display-referred, like emissive).
    Unlit,
}

/// What a texture means to a material (the channels it is read from).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TextureSlot {
    /// sRGB color, alpha in A.
    BaseColor,
    /// Tangent-space normal; X and Y in R and G (BC5), Z reconstructed.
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
    /// Height in R.
    Height,
}

/// A texture a material samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterialTexture {
    pub slot: TextureSlot,
    pub texture: Guid,
    /// Texture coordinate set (0 or 1).
    pub uv: u32,
}

/// A cooked material.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialAsset {
    pub guid: Guid,
    pub name: String,
    /// Linear RGBA.
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    /// Linear RGB.
    pub emissive: [f32; 3],
    pub shading: ShadingModel,
    /// The standard model's clear coat (D-031): its weight (0: none) and roughness.
    pub coat: f32,
    pub coat_roughness: f32,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    /// Sorted by slot, at most one per slot.
    pub textures: Vec<MaterialTexture>,
}

impl MaterialAsset {
    pub fn texture(&self, slot: TextureSlot) -> Option<&MaterialTexture> {
        self.textures
            .binary_search_by(|t| t.slot.cmp(&slot))
            .ok()
            .map(|i| &self.textures[i])
    }
}

pub fn encode(material: &MaterialAsset) -> Vec<u8> {
    cooked::encode(&MAGIC, COOKED_VERSION, material)
}

pub fn decode(bytes: &[u8]) -> Result<MaterialAsset, CookedError> {
    cooked::decode(&MAGIC, COOKED_VERSION, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_lookup() {
        let material = MaterialAsset {
            guid: Guid::from_u128(1),
            name: "M".into(),
            base_color: [1.0, 0.5, 0.25, 1.0],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            shading: ShadingModel::Unlit,
            coat: 0.5,
            coat_roughness: 0.2,
            alpha_mode: AlphaMode::Mask,
            alpha_cutoff: 0.5,
            double_sided: true,
            textures: vec![
                MaterialTexture {
                    slot: TextureSlot::BaseColor,
                    texture: Guid::from_u128(2),
                    uv: 0,
                },
                MaterialTexture {
                    slot: TextureSlot::Occlusion,
                    texture: Guid::from_u128(3),
                    uv: 1,
                },
            ],
        };
        assert_eq!(decode(&encode(&material)), Ok(material.clone()));
        assert_eq!(
            material.texture(TextureSlot::Occlusion).map(|t| t.uv),
            Some(1)
        );
        assert!(material.texture(TextureSlot::Normal).is_none());
    }
}
