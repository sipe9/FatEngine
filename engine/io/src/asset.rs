//! Cooked asset types the loader can load, and the dependencies each declares.

use fe_asset::Guid;
use fe_asset::cooked::CookedError;
use fe_asset::font::FontAsset;
use fe_asset::manifest::AssetKind;
use fe_asset::map::MapAsset;
use fe_asset::material::MaterialAsset;
use fe_asset::mesh::MeshAsset;
use fe_asset::scene::SceneAsset;
use fe_asset::shader::ShaderLibrary;
use fe_asset::texture::TextureAsset;

/// An asset another asset needs before it is usable (its handle becomes ready only once these
/// are loaded too).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dependency {
    Scene(Guid),
    Mesh(Guid),
    Material(Guid),
    Texture(Guid),
}

/// A cooked asset type: its kind, decoder and dependencies.
pub trait LoadableAsset: Sized + Send + Sync + 'static {
    const KIND: AssetKind;
    fn decode(bytes: &[u8]) -> Result<Self, CookedError>;
    /// The assets this one references, deduplicated, in a stable order.
    fn dependencies(&self) -> Vec<Dependency> {
        Vec::new()
    }
}

fn unique(deps: impl IntoIterator<Item = Dependency>) -> Vec<Dependency> {
    let mut out: Vec<Dependency> = Vec::new();
    for d in deps {
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

impl LoadableAsset for SceneAsset {
    const KIND: AssetKind = AssetKind::Scene;

    fn decode(bytes: &[u8]) -> Result<Self, CookedError> {
        fe_asset::scene::decode(bytes)
    }

    fn dependencies(&self) -> Vec<Dependency> {
        unique(self.meshes().into_iter().map(Dependency::Mesh))
    }
}

impl LoadableAsset for MeshAsset {
    const KIND: AssetKind = AssetKind::Mesh;

    fn decode(bytes: &[u8]) -> Result<Self, CookedError> {
        fe_asset::mesh::decode(bytes)
    }

    fn dependencies(&self) -> Vec<Dependency> {
        unique(
            self.submeshes
                .iter()
                .map(|s| Dependency::Material(s.material)),
        )
    }
}

impl LoadableAsset for MaterialAsset {
    const KIND: AssetKind = AssetKind::Material;

    fn decode(bytes: &[u8]) -> Result<Self, CookedError> {
        fe_asset::material::decode(bytes)
    }

    fn dependencies(&self) -> Vec<Dependency> {
        let composed = self.composed.iter().flat_map(|c| &c.textures);
        unique(
            self.textures
                .iter()
                .map(|t| t.texture)
                .chain(composed.map(|t| t.texture))
                .map(Dependency::Texture),
        )
    }
}

impl LoadableAsset for TextureAsset {
    const KIND: AssetKind = AssetKind::Texture;

    fn decode(bytes: &[u8]) -> Result<Self, CookedError> {
        fe_asset::texture::decode(bytes)
    }
}

impl LoadableAsset for MapAsset {
    const KIND: AssetKind = AssetKind::Map;

    fn decode(bytes: &[u8]) -> Result<Self, CookedError> {
        fe_asset::map::decode(bytes)
    }

    fn dependencies(&self) -> Vec<Dependency> {
        unique(
            self.settings
                .scenes
                .iter()
                .map(|p| Dependency::Scene(p.scene)),
        )
    }
}

impl LoadableAsset for FontAsset {
    const KIND: AssetKind = AssetKind::Font;

    fn decode(bytes: &[u8]) -> Result<Self, CookedError> {
        fe_asset::font::decode(bytes)
    }
}

impl LoadableAsset for ShaderLibrary {
    const KIND: AssetKind = AssetKind::Shader;

    fn decode(bytes: &[u8]) -> Result<Self, CookedError> {
        fe_asset::shader::decode(bytes)
    }
}
