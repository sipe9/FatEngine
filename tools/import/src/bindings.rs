//! Texture bindings every model importer shares: explicit settings, then discovery by file
//! name for the slots still empty.

use std::collections::BTreeSet;

use fe_cook::imported::TextureSlot;

use crate::model::ImportedScene;
use crate::settings::ImportSettings;
use crate::textures::{is_image_file, role_of, scope_of};
use crate::{ImportError, SourceReader, TextureTable};

/// Applies `settings.textures` (replacing what the source bound), then discovery, and notes
/// the images next to the source that no material uses.
pub(crate) fn finish_materials(
    scene: &mut ImportedScene,
    settings: &ImportSettings,
    reader: &mut SourceReader,
    table: &mut TextureTable,
) -> Result<(), ImportError> {
    for index in 0..scene.materials.len() {
        let name = scene.materials[index].name.clone();
        for slot in TextureSlot::ALL {
            let Some(file) = settings.texture_override(&name, slot) else {
                continue;
            };
            let key = reader.resolve(file, "").ok_or_else(|| {
                ImportError::new(format!(
                    "texture '{file}' set for {} of material '{name}' not found",
                    slot.name()
                ))
            })?;
            let texture = table.load_file(scene, reader, &key, slot)?;
            scene.materials[index].textures.insert(slot, (texture, 0));
        }
    }

    let images: Vec<String> = reader
        .list_dir()
        .into_iter()
        .filter(|f| is_image_file(f))
        .collect();
    if settings.discover_textures {
        let material_names: Vec<String> = scene
            .materials
            .iter()
            .map(|m| m.name.to_ascii_lowercase())
            .collect();
        let mut ambiguous = BTreeSet::new();
        for index in 0..scene.materials.len() {
            let own = material_names[index].clone();
            for slot in TextureSlot::ALL {
                let material = &scene.materials[index];
                let packed = material
                    .textures
                    .contains_key(&TextureSlot::MetallicRoughness);
                if material.textures.contains_key(&slot)
                    || (packed && matches!(slot, TextureSlot::Roughness | TextureSlot::Metallic))
                {
                    continue;
                }
                // Files named for this material first, then files named for no material.
                let mut found: Vec<(u8, &String)> = Vec::new();
                for want_own in [true, false] {
                    found = images
                        .iter()
                        .filter_map(|f| {
                            let (s, rank) = role_of(f)?;
                            let scope = scope_of(f).to_ascii_lowercase();
                            let ok = if want_own {
                                scope == own
                            } else {
                                !material_names.contains(&scope)
                            };
                            (s == slot && ok).then_some((rank, f))
                        })
                        .collect();
                    if !found.is_empty() {
                        break;
                    }
                }
                found.sort();
                let Some((_, chosen)) = found.first() else {
                    continue;
                };
                if found.len() > 1 {
                    let others: Vec<&str> = found[1..].iter().map(|(_, f)| f.as_str()).collect();
                    ambiguous.insert(format!(
                        "{}: using {chosen}, not {} (pick another with --texture {}=FILE)",
                        slot.name(),
                        others.join(", "),
                        slot.name()
                    ));
                }
                let key = (*chosen).clone();
                let texture = table.load_file(scene, reader, &key, slot)?;
                scene.materials[index].textures.insert(slot, (texture, 0));
            }
        }
        scene.warnings.extend(ambiguous);
    }

    let used: BTreeSet<&str> = scene.textures.iter().map(|t| t.origin.as_str()).collect();
    let unused: Vec<&str> = images
        .iter()
        .map(String::as_str)
        .filter(|f| !used.contains(f) && *f != reader.main())
        .collect();
    if !unused.is_empty() {
        scene.notes.push(format!(
            "images next to the source that no material uses: {}",
            unused.join(", ")
        ));
    }
    Ok(())
}
