//! Built-in asset processors.

use fe_asset::manifest::AssetKind;
use fe_asset::map;

use crate::map_source::MapSource;
use crate::session::{CookContext, CookedAsset, Processor};
use crate::{CookError, MAP_SOURCE_EXTENSION};

/// Intermediate map (`.fmap`) -> cooked map (`.cmap`).
#[derive(Debug, Clone, Copy, Default)]
pub struct MapProcessor;

impl Processor for MapProcessor {
    fn id(&self) -> &'static str {
        "fe.map"
    }

    fn version(&self) -> u32 {
        2 // 2: scene placements
    }

    fn format_version(&self) -> u32 {
        map::COOKED_VERSION
    }

    fn source_extension(&self) -> &'static str {
        MAP_SOURCE_EXTENSION
    }

    fn cooked_extension(&self) -> &'static str {
        map::COOKED_EXTENSION
    }

    fn kind(&self) -> AssetKind {
        AssetKind::Map
    }

    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        let bytes = ctx.read_source(self, name)?;
        let path = ctx.display_path(&format!("Content/{name}.{MAP_SOURCE_EXTENSION}"));
        let text = String::from_utf8(bytes).map_err(|_| CookError::invalid(&path, "not UTF-8"))?;
        let asset = MapSource::parse(&text, &path)?.to_asset(&path)?;
        for placement in &asset.settings.scenes {
            let scene = ctx.resolve(placement.scene).map_err(|_| {
                CookError::invalid(
                    &path,
                    format!(
                        "places scene {}, which is not in the project",
                        placement.scene
                    ),
                )
            })?;
            let scene = scene.to_owned();
            // Tracked: the map recooks if the scene file goes away or changes.
            if ctx
                .read_file(&crate::source_path(
                    &scene,
                    crate::imported::SCENE_EXTENSION,
                ))
                .is_err()
            {
                return Err(CookError::invalid(
                    &path,
                    format!(
                        "places '{scene}' ({}), which is not a scene",
                        placement.scene
                    ),
                ));
            }
            // Override materials exist (validation checks they are materials).
            for guid in placement
                .materials
                .iter()
                .flat_map(|&(from, to)| [from, to])
            {
                ctx.resolve(guid).map_err(|_| {
                    CookError::invalid(
                        &path,
                        format!("overrides material {guid}, which is not in the project"),
                    )
                })?;
            }
        }
        Ok(CookedAsset {
            guid: asset.guid,
            bytes: map::encode(&asset),
            derived: Vec::new(),
        })
    }
}

/// The texture and material processors of the default set (they use the shared DDC).
static TEXTURE_PROCESSOR: crate::TextureProcessor = crate::TextureProcessor::new();
static MATERIAL_PROCESSOR: crate::MaterialProcessor = crate::MaterialProcessor::new();
static MATERIAL_INSTANCE_PROCESSOR: crate::MaterialInstanceProcessor =
    crate::MaterialInstanceProcessor::new();

/// The processors used by `fe-cook` and cook-on-the-fly.
pub fn default_processors() -> Vec<&'static dyn Processor> {
    vec![
        &MapProcessor,
        &crate::ShaderProcessor,
        &crate::FontProcessor,
        &crate::MeshProcessor,
        &MATERIAL_PROCESSOR,
        &MATERIAL_INSTANCE_PROCESSOR,
        &TEXTURE_PROCESSOR,
        &crate::SceneProcessor,
    ]
}
