//! Material and scene processors.
//!
//! - **Material** (`.fmat` → `.cmat`): parameters and texture references by GUID. Every bound
//!   texture must exist and suit its slot (a normal map in the base color slot is an error).
//!   A material with layers bakes its stack into derived textures (`material_bake`).
//! - **Material instance** (`.fmi` → `.cmat`, D-031): its parent `.fmat` with the instance's
//!   overrides, cooked as a plain material. Its own texture overrides are checked like a
//!   material's; the parent's were checked by the parent's cook.
//! - **Scene** (`.fscene` → `.cscene`): the node hierarchy with world transforms and world
//!   bounds resolved, so loading a scene needs no hierarchy math.
//!
//! Both read the intermediate files of the assets they reference (tracked like any input), so
//! any change to a referenced texture or mesh file (its settings, bounds or sidecar hash)
//! recooks them too. Both are cheap; the expensive work stays in the texture and mesh cooks.

use fe_asset::manifest::AssetKind;
use fe_asset::material::{self, MaterialAsset, MaterialTexture};
use fe_asset::mesh::Aabb;
use fe_asset::scene::{self, SceneAsset, SceneNode};

use crate::CookError;
use crate::imported::{
    self, AlphaMode, MATERIAL_EXTENSION, MATERIAL_INSTANCE_EXTENSION, MESH_EXTENSION,
    MaterialInstanceSource, MaterialSource, MeshSource, SCENE_EXTENSION, SceneSource, ShadingModel,
    TEXTURE_EXTENSION, TextureBinding, TextureSlot, TextureSource,
};
use crate::session::{CookContext, CookedAsset, Processor};

/// Reads (tracked) and parses the intermediate file of asset `name` with `extension`.
pub(crate) fn read_intermediate<T: serde::de::DeserializeOwned>(
    ctx: &mut CookContext<'_>,
    name: &str,
    extension: &str,
) -> Result<(T, std::path::PathBuf), CookError> {
    let path = crate::source_path(name, extension);
    let display = ctx.display_path(&path);
    let bytes = ctx.read_file(&path)?;
    let text = String::from_utf8(bytes).map_err(|_| CookError::invalid(&display, "not UTF-8"))?;
    Ok((imported::parse(&text, &display)?, display))
}

/// Intermediate material (`.fmat`) → cooked material (`.cmat`).
#[derive(Debug, Default)]
pub struct MaterialProcessor {
    /// Encodes baked stacks; `None`: the process-wide DDC ([`fe_ddc::Ddc::shared`]).
    ddc: Option<fe_ddc::Ddc>,
}

impl MaterialProcessor {
    /// A processor using the shared DDC.
    pub const fn new() -> MaterialProcessor {
        MaterialProcessor { ddc: None }
    }

    /// A processor using its own DDC (tests, tools that must not touch the user's cache).
    pub fn with_ddc(ddc: fe_ddc::Ddc) -> MaterialProcessor {
        MaterialProcessor { ddc: Some(ddc) }
    }

    fn ddc(&self) -> &fe_ddc::Ddc {
        self.ddc.as_ref().unwrap_or_else(|| fe_ddc::Ddc::shared())
    }
}

/// The cooked form of a checked material: plain, or its stack baked into derived textures.
fn cook_material(
    ctx: &mut CookContext<'_>,
    display: &std::path::Path,
    source: &MaterialSource,
    ddc: &fe_ddc::Ddc,
) -> Result<CookedAsset, CookError> {
    let (asset, derived) = if source.layers.is_empty() {
        (material_asset(source), Vec::new())
    } else if source.compose == crate::imported::ComposeMode::Composed {
        (
            crate::material_bake::compose(ctx, display, source)?,
            Vec::new(),
        )
    } else {
        crate::material_bake::bake(ctx, display, source, ddc)?
    };
    Ok(CookedAsset {
        guid: asset.guid,
        bytes: material::encode(&asset),
        derived,
    })
}

impl Processor for MaterialProcessor {
    fn id(&self) -> &'static str {
        "fe.material"
    }

    fn version(&self) -> u32 {
        1
    }

    fn format_version(&self) -> u32 {
        material::COOKED_VERSION
    }

    fn source_extension(&self) -> &'static str {
        MATERIAL_EXTENSION
    }

    fn cooked_extension(&self) -> &'static str {
        material::COOKED_EXTENSION
    }

    fn kind(&self) -> AssetKind {
        AssetKind::Material
    }

    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        let (source, display): (MaterialSource, _) =
            read_intermediate(ctx, name, MATERIAL_EXTENSION)?;
        source
            .validate()
            .map_err(|e| CookError::invalid(&display, e))?;
        for (&slot, binding) in &source.textures {
            check_texture(ctx, &display, slot, binding)?;
        }
        cook_material(ctx, &display, &source, self.ddc())
    }
}

/// Checks that the texture bound to `slot` is in the project, is a texture and has the usage
/// the slot needs (reading its intermediate file, so its settings are a dependency).
fn check_texture(
    ctx: &mut CookContext<'_>,
    display: &std::path::Path,
    slot: TextureSlot,
    binding: &TextureBinding,
) -> Result<(), CookError> {
    let guid = binding.texture.guid();
    let missing = || {
        CookError::invalid(
            display,
            format!("{} texture {guid} is not in the project", slot.name()),
        )
    };
    let texture_name = ctx.resolve(guid).map_err(|_| missing())?.to_owned();
    let (texture, _): (TextureSource, _) = read_intermediate(ctx, &texture_name, TEXTURE_EXTENSION)
        .map_err(|_| {
            CookError::invalid(
                display,
                format!(
                    "{} texture {guid} ('{texture_name}') is not a texture",
                    slot.name()
                ),
            )
        })?;
    if texture.settings.usage != slot.usage() {
        return Err(CookError::invalid(
            display,
            format!(
                "{} texture '{texture_name}' has usage {:?}, the slot needs {:?} (fix \
                 the texture's settings or bind another texture)",
                slot.name(),
                texture.settings.usage,
                slot.usage()
            ),
        ));
    }
    Ok(())
}

/// The cooked form of a (checked) material source, without its layers.
pub(crate) fn material_asset(source: &MaterialSource) -> MaterialAsset {
    let mut textures: Vec<MaterialTexture> = source
        .textures
        .iter()
        .map(|(&slot, binding)| MaterialTexture {
            slot: runtime_slot(slot),
            texture: binding.texture.guid(),
            uv: binding.uv,
        })
        .collect();
    textures.sort_by_key(|t| t.slot);
    MaterialAsset {
        guid: source.guid,
        name: source.name.clone(),
        base_color: source.base_color,
        metallic: source.metallic,
        roughness: source.roughness,
        emissive: source.emissive,
        shading: match source.shading {
            ShadingModel::Standard => material::ShadingModel::Standard,
            ShadingModel::Unlit => material::ShadingModel::Unlit,
        },
        coat: source.coat,
        coat_roughness: source.coat_roughness,
        alpha_mode: match source.alpha_mode {
            AlphaMode::Opaque => material::AlphaMode::Opaque,
            AlphaMode::Mask => material::AlphaMode::Mask,
            AlphaMode::Blend => material::AlphaMode::Blend,
        },
        alpha_cutoff: source.alpha_cutoff,
        double_sided: source.double_sided,
        textures,
        composed: None,
    }
}

/// Material instance (`.fmi`) → cooked material (`.cmat`): the parent material's values with
/// the instance's overrides (D-031). An instance of a material with layers bakes the stack
/// with its overrides into textures of its own.
#[derive(Debug, Default)]
pub struct MaterialInstanceProcessor {
    /// Encodes baked stacks; `None`: the process-wide DDC.
    ddc: Option<fe_ddc::Ddc>,
}

impl MaterialInstanceProcessor {
    /// A processor using the shared DDC.
    pub const fn new() -> MaterialInstanceProcessor {
        MaterialInstanceProcessor { ddc: None }
    }

    /// A processor using its own DDC.
    pub fn with_ddc(ddc: fe_ddc::Ddc) -> MaterialInstanceProcessor {
        MaterialInstanceProcessor { ddc: Some(ddc) }
    }

    fn ddc(&self) -> &fe_ddc::Ddc {
        self.ddc.as_ref().unwrap_or_else(|| fe_ddc::Ddc::shared())
    }
}

impl Processor for MaterialInstanceProcessor {
    fn id(&self) -> &'static str {
        "fe.material_instance"
    }

    fn version(&self) -> u32 {
        1
    }

    fn format_version(&self) -> u32 {
        material::COOKED_VERSION
    }

    fn source_extension(&self) -> &'static str {
        MATERIAL_INSTANCE_EXTENSION
    }

    fn cooked_extension(&self) -> &'static str {
        material::COOKED_EXTENSION
    }

    fn kind(&self) -> AssetKind {
        AssetKind::Material
    }

    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        let (instance, display): (MaterialInstanceSource, _) =
            read_intermediate(ctx, name, MATERIAL_INSTANCE_EXTENSION)?;
        instance
            .validate()
            .map_err(|e| CookError::invalid(&display, e))?;
        let guid = instance.parent.guid();
        let parent_name = ctx
            .resolve(guid)
            .map_err(|_| {
                CookError::invalid(&display, format!("parent {guid} is not in the project"))
            })?
            .to_owned();
        // The parent's file is a dependency: editing it recooks every instance.
        let (parent, _): (MaterialSource, _) =
            read_intermediate(ctx, &parent_name, MATERIAL_EXTENSION).map_err(|_| {
                CookError::invalid(
                    &display,
                    format!(
                        "parent '{parent_name}' is not a material (.fmat); an instance of an \
                         instance names that instance's parent and copies its overrides"
                    ),
                )
            })?;
        for (&slot, binding) in &instance.textures {
            if let Some(binding) = binding {
                check_texture(ctx, &display, slot, binding)?;
            }
        }
        let flattened = instance.apply(&parent);
        flattened
            .validate()
            .map_err(|e| CookError::invalid(&display, e))?;
        cook_material(ctx, &display, &flattened, self.ddc())
    }
}

fn runtime_slot(slot: TextureSlot) -> material::TextureSlot {
    match slot {
        TextureSlot::BaseColor => material::TextureSlot::BaseColor,
        TextureSlot::Normal => material::TextureSlot::Normal,
        TextureSlot::MetallicRoughness => material::TextureSlot::MetallicRoughness,
        TextureSlot::Roughness => material::TextureSlot::Roughness,
        TextureSlot::Metallic => material::TextureSlot::Metallic,
        TextureSlot::Occlusion => material::TextureSlot::Occlusion,
        TextureSlot::Emissive => material::TextureSlot::Emissive,
        TextureSlot::Specular => material::TextureSlot::Specular,
        TextureSlot::Height => material::TextureSlot::Height,
    }
}

/// Intermediate scene (`.fscene`) → cooked scene (`.cscene`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SceneProcessor;

impl Processor for SceneProcessor {
    fn id(&self) -> &'static str {
        "fe.scene"
    }

    fn version(&self) -> u32 {
        1
    }

    fn format_version(&self) -> u32 {
        scene::COOKED_VERSION
    }

    fn source_extension(&self) -> &'static str {
        SCENE_EXTENSION
    }

    fn cooked_extension(&self) -> &'static str {
        scene::COOKED_EXTENSION
    }

    fn kind(&self) -> AssetKind {
        AssetKind::Scene
    }

    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        let (source, display): (SceneSource, _) = read_intermediate(ctx, name, SCENE_EXTENSION)?;
        source
            .validate()
            .map_err(|e| CookError::invalid(&display, e))?;
        let mut nodes: Vec<SceneNode> = Vec::with_capacity(source.nodes.len());
        let mut scene_bounds: Option<Aabb> = None;
        for node in &source.nodes {
            let local = trs_matrix(node.translation, node.rotation, node.scale);
            let world = match node.parent {
                Some(p) => mul(&nodes[p as usize].world, &local),
                None => local,
            };
            let (mesh, bounds) = match node.mesh {
                Some(mesh) => {
                    let guid = mesh.guid();
                    let mesh_name = ctx
                        .resolve(guid)
                        .map_err(|_| {
                            CookError::invalid(
                                &display,
                                format!(
                                    "node '{}' places mesh {guid}, which is not in the project",
                                    node.name
                                ),
                            )
                        })?
                        .to_owned();
                    let (mesh_source, _): (MeshSource, _) =
                        read_intermediate(ctx, &mesh_name, MESH_EXTENSION).map_err(|_| {
                            CookError::invalid(
                                &display,
                                format!(
                                    "node '{}' places '{mesh_name}', which is not a mesh",
                                    node.name
                                ),
                            )
                        })?;
                    let local_bounds = Aabb {
                        min: mesh_source.bounds.min,
                        max: mesh_source.bounds.max,
                    };
                    let world_bounds =
                        Aabb::of(local_bounds.corners().map(|c| transform_point(&world, c)))
                            .expect("eight corners");
                    scene_bounds = Some(match scene_bounds {
                        Some(b) => b.union(&world_bounds),
                        None => world_bounds,
                    });
                    (Some(guid), Some(world_bounds))
                }
                None => (None, None),
            };
            nodes.push(SceneNode {
                name: node.name.clone(),
                parent: node.parent,
                translation: node.translation,
                rotation: node.rotation,
                scale: node.scale,
                world,
                mesh,
                bounds,
            });
        }
        let asset = SceneAsset {
            guid: source.guid,
            name: source.name.clone(),
            nodes,
            bounds: scene_bounds,
        };
        Ok(CookedAsset {
            guid: asset.guid,
            bytes: scene::encode(&asset),
            derived: Vec::new(),
        })
    }
}

type Mat4 = [[f32; 4]; 4];

/// Column-major `T · R · S` (the quaternion is normalized first).
fn trs_matrix(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> Mat4 {
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    let [x, y, z, w] = q.map(|v| v / len);
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    [
        [
            (1.0 - 2.0 * (yy + zz)) * s[0],
            2.0 * (xy + wz) * s[0],
            2.0 * (xz - wy) * s[0],
            0.0,
        ],
        [
            2.0 * (xy - wz) * s[1],
            (1.0 - 2.0 * (xx + zz)) * s[1],
            2.0 * (yz + wx) * s[1],
            0.0,
        ],
        [
            2.0 * (xz + wy) * s[2],
            2.0 * (yz - wx) * s[2],
            (1.0 - 2.0 * (xx + yy)) * s[2],
            0.0,
        ],
        [t[0], t[1], t[2], 1.0],
    ]
}

/// `a · b` for column-major matrices.
fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    std::array::from_fn(|c| std::array::from_fn(|r| (0..4).map(|k| a[k][r] * b[c][k]).sum()))
}

fn transform_point(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trs_composes_scale_then_rotation_then_translation() {
        // 90° about +Y: +X → −Z.
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let m = trs_matrix([10.0, 0.0, 0.0], [0.0, h, 0.0, h], [2.0, 1.0, 1.0]);
        let p = transform_point(&m, [1.0, 0.0, 0.0]);
        assert!((p[0] - 10.0).abs() < 1e-5 && p[1].abs() < 1e-6 && (p[2] + 2.0).abs() < 1e-5);
        // A child at +1 X of a parent translated by +5 Y.
        let parent = trs_matrix([0.0, 5.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        let child = trs_matrix([1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        assert_eq!(
            transform_point(&mul(&parent, &child), [0.0; 3]),
            [1.0, 5.0, 0.0]
        );
    }
}
