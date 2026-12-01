//! Image importer: one PNG, JPEG or TGA file becomes one texture. The usage comes from the
//! file name (`rock_normal.png` is a normal map; see [`crate::textures::role_of`]), else color.

use std::collections::BTreeMap;

use fe_cook::imported::TextureSlot;

use crate::model::ImportedScene;
use crate::settings::{Axis, ImportSettings, NormalsMode};
use crate::textures::{IMAGE_EXTENSIONS, role_of};
use crate::{ImportError, Importer, SourceReader, TextureTable};

#[derive(Debug)]
pub struct ImageImporter;

impl Importer for ImageImporter {
    fn id(&self) -> &'static str {
        "fe.image"
    }

    fn version(&self) -> u32 {
        1
    }

    fn extensions(&self) -> &'static [&'static str] {
        &IMAGE_EXTENSIONS
    }

    fn default_settings(&self) -> ImportSettings {
        // Geometry settings do not apply; kept so every record has the same shape.
        ImportSettings {
            scale: 1.0,
            up: Axis::PosY,
            forward: Axis::NegZ,
            normals: NormalsMode::Import,
            discover_textures: false,
            textures: BTreeMap::new(),
            virtual_geometry: false,
            virtual_textures: false,
        }
    }

    fn import(
        &self,
        reader: &mut SourceReader,
        _settings: &ImportSettings,
    ) -> Result<ImportedScene, ImportError> {
        let main = reader.main().to_owned();
        let slot = role_of(&main).map_or(TextureSlot::BaseColor, |(slot, _)| slot);
        let mut scene = ImportedScene::default();
        TextureTable::default().load_file(&mut scene, reader, &main, slot)?;
        Ok(scene)
    }
}
