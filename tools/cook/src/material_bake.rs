//! Baking a material's layer stack into textures (D-031, materials.md slice 3b).
//!
//! A material with `layers` cooks to a material that samples baked textures in place of its
//! own: its values and textures are the stack's base, each layer is evaluated over it with
//! `fe_material`, and the result is written as derived textures of the material (their GUIDs
//! derive from the material's, so they survive recooks):
//!
//! | Suffix | Holds | Bound to |
//! |---|---|---|
//! | `base_color` | linear RGB and the material's alpha, stored sRGB | base colour |
//! | `orm` | occlusion, roughness, metallic in R, G, B | metallic-roughness (and occlusion, if the stack has any) |
//! | `normal` | tangent-space normals (only if the stack reads a normal map) | normal |
//! | `emissive` | emission divided by its largest value, which becomes the material's emissive factor (only if the stack emits) | emissive |
//!
//! With `bake_virtual` every baked texture is a virtual texture (streamed in tiles); they are
//! all one size, so they stream as one stack.
//!
//! A layer whose source is another material (a library preset) is resolved first into a
//! texture set of that material's values and textures, read as tracked inputs.
//!
//! The cooked material's factors become identity, so the shaders see exactly the baked
//! values. Every texture the stack reads is a tracked input: editing one recooks the material.
//!
//! With `compose: composed` nothing is baked ([`compose`], slice 4): the cooked material
//! carries the stack's compose program and the textures it reads, and the runtime composes its
//! virtual texture tiles on the GPU as views need them.

use std::collections::BTreeMap;
use std::path::Path;

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;
use fe_asset::material::{self, MaterialAsset, MaterialTexture};
use fe_material as fm;

use crate::CookError;
use crate::imported::{
    BlendMode, LayerMask, LayerSource, MATERIAL_EXTENSION, MATERIAL_INSTANCE_EXTENSION,
    MAX_BAKE_SIZE, MaskCombine, MaterialInstanceSource, MaterialSource, NoiseType, NormalBlendMode,
    TEXTURE_EXTENSION, TextureBinding, TextureSettings, TextureSlot, TextureSource, TextureUsage,
    UvTransform,
};
use crate::session::{CookContext, DerivedAsset, derived_name};
use crate::texture_cook::{self, Plane};

pub const BASE_COLOR: &str = "base_color";
pub const ORM: &str = "orm";
pub const NORMAL: &str = "normal";
pub const EMISSIVE: &str = "emissive";
/// Every suffix a bake may write (hot reload looks for all of them).
pub const SUFFIXES: [&str; 4] = [BASE_COLOR, ORM, NORMAL, EMISSIVE];

/// The decoded textures a stack reads, by GUID.
type Images = BTreeMap<Guid, Plane>;

/// The settings of each texture a stack reads, by GUID.
type Settings = BTreeMap<Guid, TextureSettings>;

/// Bakes the stack of `source` (validated, with layers). Returns the cooked material, which
/// samples the baked textures, and the textures.
pub(crate) fn bake(
    ctx: &mut CookContext<'_>,
    display: &Path,
    source: &MaterialSource,
    ddc: &fe_ddc::Ddc,
) -> Result<(MaterialAsset, Vec<DerivedAsset>), CookError> {
    fe_core::profile_scope!("bake material stack", source.name);
    let resolved = resolve_materials(ctx, display, source)?;
    let source = &resolved;
    let (images, _) = read_images(ctx, display, source)?;
    let stack = stack(source, &images);
    let [width, height] = source.bake_size.unwrap_or_else(|| {
        let size = default_size(source, &images);
        if source.bake_virtual {
            let side = size[0]
                .max(size[1])
                .next_power_of_two()
                .clamp(fe_asset::texture::MIN_VIRTUAL_SIZE, MAX_BAKE_SIZE);
            [side, side]
        } else {
            size
        }
    });
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let baked = stack.bake(width, height, threads);

    let reads_normals = slots(source).any(|(slot, _)| slot == TextureSlot::Normal);
    let has_occlusion = slots(source).any(|(slot, _)| slot == TextureSlot::Occlusion)
        || source
            .layers
            .iter()
            .any(|l| matches!(l.source, LayerSource::Fill { occlusion, .. } if occlusion != 1.0));
    let peak = baked
        .emissive
        .texels
        .iter()
        .flat_map(|t| &t[..3])
        .fold(0.0f32, |a, &b| a.max(b));

    let mut outputs: Vec<(&str, Plane, TextureSettings)> = vec![
        (
            BASE_COLOR,
            baked.base_color,
            TextureSettings::for_usage(TextureUsage::Color),
        ),
        (
            ORM,
            baked.orm,
            TextureSettings::for_usage(TextureUsage::Linear),
        ),
    ];
    if reads_normals {
        outputs.push((
            NORMAL,
            baked.normal,
            TextureSettings::for_usage(TextureUsage::Normal),
        ));
    }
    if peak > 0.0 {
        let mut emissive = baked.emissive;
        for t in &mut emissive.texels {
            for v in &mut t[..3] {
                *v /= peak;
            }
        }
        outputs.push((
            EMISSIVE,
            emissive,
            TextureSettings::for_usage(TextureUsage::Color),
        ));
    }

    let mut cooked = crate::scene_cook::material_asset(source);
    cooked.base_color = [1.0; 4];
    cooked.metallic = 1.0;
    cooked.roughness = 1.0;
    cooked.emissive = [peak; 3];
    cooked.textures.clear();
    let mut derived = Vec::with_capacity(outputs.len());
    for (suffix, plane, mut settings) in outputs {
        settings.virtual_texture = source.bake_virtual;
        let guid = crate::session::derived_guid(source.guid, suffix);
        let bytes = texture_cook::encode_generated(
            ddc,
            plane,
            settings,
            guid,
            &derived_name(&source.name, suffix),
        )
        .map_err(|e| CookError::invalid(display, format!("baking the layer stack: {e}")))?;
        let mut bind = |slot| {
            cooked.textures.push(MaterialTexture {
                slot,
                texture: guid,
                uv: 0,
            })
        };
        match suffix {
            BASE_COLOR => bind(material::TextureSlot::BaseColor),
            ORM => {
                bind(material::TextureSlot::MetallicRoughness);
                if has_occlusion {
                    bind(material::TextureSlot::Occlusion);
                }
            }
            NORMAL => bind(material::TextureSlot::Normal),
            _ => bind(material::TextureSlot::Emissive),
        }
        derived.push(DerivedAsset {
            suffix: suffix.to_owned(),
            kind: AssetKind::Texture,
            extension: fe_asset::texture::COOKED_EXTENSION.to_owned(),
            bytes,
        });
    }
    cooked.textures.sort_by_key(|t| t.slot);
    Ok((cooked, derived))
}

/// The editor's thumbnails of `source`'s stack (see [`fm::Stack::previews`]), resolved and
/// read as the bake does: what the panel shows is what the bake makes.
pub(crate) fn previews(
    ctx: &mut CookContext<'_>,
    display: &Path,
    source: &MaterialSource,
    size: u32,
) -> Result<fm::Previews, CookError> {
    let resolved = resolve_materials(ctx, display, source)?;
    let (images, _) = read_images(ctx, display, &resolved)?;
    Ok(stack(&resolved, &images).previews(size))
}

/// The cooked form of a stack composed at runtime (`compose: composed`): the material with
/// identity factors and no textures, carrying the compose program, its size and the textures
/// its slots read (which must not be virtual: the kernel reads them whole).
pub(crate) fn compose(
    ctx: &mut CookContext<'_>,
    display: &Path,
    source: &MaterialSource,
) -> Result<MaterialAsset, CookError> {
    let resolved = resolve_materials(ctx, display, source)?;
    let source = &resolved;
    let (images, settings) = read_images(ctx, display, source)?;
    let size = match source.bake_size {
        Some([w, _]) => w,
        None => {
            let [w, h] = default_size(source, &images);
            w.max(h)
                .next_power_of_two()
                .clamp(fe_asset::texture::MIN_VIRTUAL_SIZE, MAX_BAKE_SIZE)
        }
    };
    let stack = stack(source, &images);
    let program = stack.program();
    let mut textures = Vec::with_capacity(program.textures.len());
    for image in &program.textures {
        let (&guid, plane) = images
            .iter()
            .find(|(_, plane)| std::ptr::eq(*plane, *image))
            .expect("the program's images are the stack's");
        let settings = settings[&guid];
        if settings.virtual_texture {
            let name = ctx.resolve(guid).unwrap_or("?").to_owned();
            return Err(CookError::invalid(
                display,
                format!(
                    "a composed stack reads texture '{name}', which is virtual; composing reads \
                     textures whole (cook it regular)"
                ),
            ));
        }
        let read = match settings.usage {
            TextureUsage::Normal => material::ComposeRead::NormalMap,
            // A gray image cooks to one channel (BC4); read it back as gray.
            TextureUsage::Linear if plane.texels.iter().all(|t| t[0] == t[1] && t[1] == t[2]) => {
                material::ComposeRead::Gray
            }
            TextureUsage::Linear | TextureUsage::Color => material::ComposeRead::Rgba,
        };
        textures.push(material::ComposeTexture {
            texture: guid,
            read,
        });
    }
    let mut cooked = crate::scene_cook::material_asset(source);
    cooked.base_color = [1.0; 4];
    cooked.metallic = 1.0;
    cooked.roughness = 1.0;
    cooked.emissive = [1.0; 3];
    cooked.textures.clear();
    cooked.composed = Some(material::ComposedStack {
        size,
        words: program.words,
        textures,
    });
    Ok(cooked)
}

/// `source` with each layer that takes another material's values (a library preset) turned
/// into the texture set of that material's own values and textures, checked again as a whole.
fn resolve_materials(
    ctx: &mut CookContext<'_>,
    display: &Path,
    source: &MaterialSource,
) -> Result<MaterialSource, CookError> {
    let mut resolved = source.clone();
    for layer in &mut resolved.layers {
        let LayerSource::Material {
            material,
            transform,
            hex,
        } = &layer.source
        else {
            continue;
        };
        let used = read_material(ctx, display, material.guid(), &layer.name)?;
        if !used.layers.is_empty() {
            return Err(CookError::invalid(
                display,
                format!(
                    "layer '{}': material '{}' has layers of its own; a layer's source material must not",
                    layer.name, used.name
                ),
            ));
        }
        layer.source = LayerSource::TextureSet {
            base_color: used.base_color,
            metallic: used.metallic,
            roughness: used.roughness,
            emissive: used.emissive,
            height_scale: 1.0,
            textures: used.textures,
            transform: *transform,
            hex: *hex,
        };
    }
    resolved
        .validate()
        .map_err(|e| CookError::invalid(display, e))?;
    Ok(resolved)
}

/// The material `guid` (a `.fmat`, or an `.fmi` flattened over its parent), read as tracked
/// inputs, for layer `layer`.
fn read_material(
    ctx: &mut CookContext<'_>,
    display: &Path,
    guid: Guid,
    layer: &str,
) -> Result<MaterialSource, CookError> {
    let invalid = |m: String| CookError::invalid(display, format!("layer '{layer}': {m}"));
    let name = ctx
        .resolve(guid)
        .map_err(|_| invalid(format!("material {guid} is not in the project")))?
        .to_owned();
    match crate::scene_cook::read_intermediate::<MaterialSource>(ctx, &name, MATERIAL_EXTENSION) {
        Ok((m, _)) => return Ok(m),
        Err(CookError::Io { .. }) => {}
        Err(e) => return Err(e),
    }
    let (instance, _): (MaterialInstanceSource, _) =
        crate::scene_cook::read_intermediate(ctx, &name, MATERIAL_INSTANCE_EXTENSION)
            .map_err(|_| invalid(format!("'{name}' is not a material")))?;
    let parent = instance.parent.guid();
    let parent_name = ctx
        .resolve(parent)
        .map_err(|_| {
            invalid(format!(
                "the parent {parent} of '{name}' is not in the project"
            ))
        })?
        .to_owned();
    let (parent, _): (MaterialSource, _) =
        crate::scene_cook::read_intermediate(ctx, &parent_name, MATERIAL_EXTENSION)?;
    Ok(instance.apply(&parent))
}

/// Every texture binding of the stack's sources (the material's own and its layers').
fn slots(source: &MaterialSource) -> impl Iterator<Item = (TextureSlot, &TextureBinding)> {
    let own = source.textures.iter().map(|(&s, b)| (s, b));
    let layers = source.layers.iter().flat_map(|l| match &l.source {
        LayerSource::TextureSet { textures, .. } => Some(textures.iter().map(|(&s, b)| (s, b))),
        LayerSource::Fill { .. } | LayerSource::Material { .. } => None,
    });
    own.chain(layers.flatten())
}

/// Reads and decodes every texture the stack reads, checking each suits its use; with their
/// settings.
fn read_images(
    ctx: &mut CookContext<'_>,
    display: &Path,
    source: &MaterialSource,
) -> Result<(Images, Settings), CookError> {
    let mut uses: Vec<(Guid, Option<TextureSlot>)> = slots(source)
        .map(|(slot, binding)| (binding.texture.guid(), Some(slot)))
        .collect();
    for layer in &source.layers {
        for mask in &layer.mask {
            if let LayerMask::Texture { texture, .. } = mask {
                uses.push((texture.guid(), None));
            }
        }
    }
    let mut images = Images::new();
    let mut settings = Settings::new();
    for (guid, slot) in uses {
        let what = slot.map_or("mask".to_owned(), |s| s.name().to_owned());
        let name = ctx
            .resolve(guid)
            .map_err(|_| {
                CookError::invalid(
                    display,
                    format!("{what} texture {guid} is not in the project"),
                )
            })?
            .to_owned();
        let (texture, _): (TextureSource, _) =
            crate::scene_cook::read_intermediate(ctx, &name, TEXTURE_EXTENSION).map_err(|_| {
                CookError::invalid(
                    display,
                    format!("{what} texture {guid} ('{name}') is not a texture"),
                )
            })?;
        let needs = slot.map_or(TextureUsage::Linear, TextureSlot::usage);
        if texture.settings.usage != needs {
            return Err(CookError::invalid(
                display,
                format!(
                    "{what} texture '{name}' has usage {:?}, its use needs {needs:?}",
                    texture.settings.usage
                ),
            ));
        }
        if images.contains_key(&guid) {
            continue;
        }
        settings.insert(guid, texture.settings);
        let bytes = ctx.read_bulk(&crate::TextureProcessor::new(), &name, &texture.bulk[0])?;
        let plane = texture_cook::decode_plane(&texture, &bytes)
            .map_err(|e| CookError::invalid(display, format!("texture '{name}': {e}")))?;
        images.insert(guid, plane);
    }
    Ok((images, settings))
}

/// The largest texture the stack reads, scaled by its tiling, at most [`MAX_BAKE_SIZE`].
fn default_size(source: &MaterialSource, images: &Images) -> [u32; 2] {
    let mut size = [0u32; 2];
    let mut grow = |guid: Guid, t: &UvTransform| {
        let image = &images[&guid];
        let w = (image.width as f32 * t.scale[0].abs()).ceil() as u32;
        let h = (image.height as f32 * t.scale[1].abs()).ceil() as u32;
        size = [size[0].max(w), size[1].max(h)];
    };
    let identity = UvTransform::default();
    for binding in source.textures.values() {
        grow(binding.texture.guid(), &identity);
    }
    for layer in &source.layers {
        if let LayerSource::TextureSet {
            textures,
            transform,
            ..
        } = &layer.source
        {
            for binding in textures.values() {
                grow(binding.texture.guid(), transform);
            }
        }
        for mask in &layer.mask {
            if let LayerMask::Texture {
                texture, transform, ..
            } = mask
            {
                grow(texture.guid(), transform);
            }
        }
    }
    if size == [0, 0] {
        return [4, 4];
    }
    size.map(|v| v.clamp(1, MAX_BAKE_SIZE))
}

fn transform(t: &UvTransform) -> fm::Transform {
    fm::Transform {
        scale: t.scale,
        offset: t.offset,
    }
}

fn set_textures<'a>(
    textures: &BTreeMap<TextureSlot, TextureBinding>,
    images: &'a Images,
) -> fm::SetTextures<'a> {
    let get = |slot| textures.get(&slot).map(|b| &images[&b.texture.guid()]);
    fm::SetTextures {
        base_color: get(TextureSlot::BaseColor),
        normal: get(TextureSlot::Normal),
        metallic_roughness: get(TextureSlot::MetallicRoughness),
        roughness: get(TextureSlot::Roughness),
        metallic: get(TextureSlot::Metallic),
        occlusion: get(TextureSlot::Occlusion),
        emissive: get(TextureSlot::Emissive),
        height: get(TextureSlot::Height),
    }
}

fn blend(mode: BlendMode) -> fm::Blend {
    match mode {
        BlendMode::Normal => fm::Blend::Normal,
        BlendMode::Multiply => fm::Blend::Multiply,
        BlendMode::Add => fm::Blend::Add,
        BlendMode::Subtract => fm::Blend::Subtract,
        BlendMode::Screen => fm::Blend::Screen,
        BlendMode::Overlay => fm::Blend::Overlay,
        BlendMode::Darken => fm::Blend::Darken,
        BlendMode::Lighten => fm::Blend::Lighten,
        BlendMode::PassThrough => fm::Blend::PassThrough,
    }
}

fn combine(c: MaskCombine) -> fm::Combine {
    match c {
        MaskCombine::Multiply => fm::Combine::Multiply,
        MaskCombine::Add => fm::Combine::Add,
        MaskCombine::Subtract => fm::Combine::Subtract,
        MaskCombine::Max => fm::Combine::Max,
        MaskCombine::Min => fm::Combine::Min,
    }
}

/// The stack of `source` over its decoded textures.
fn stack<'a>(source: &MaterialSource, images: &'a Images) -> fm::Stack<'a> {
    let base = fm::Source::TextureSet {
        factors: fm::Factors {
            base_color: source.base_color,
            metallic: source.metallic,
            roughness: source.roughness,
            emissive: source.emissive,
            height: 1.0,
        },
        textures: set_textures(&source.textures, images),
        transform: fm::Transform::IDENTITY,
        hex: None,
    };
    let layers = source
        .layers
        .iter()
        .map(|layer| fm::Layer {
            source: match &layer.source {
                LayerSource::Fill {
                    base_color,
                    metallic,
                    roughness,
                    occlusion,
                    emissive,
                    height,
                } => fm::Source::Fill(fm::Surface {
                    base_color: *base_color,
                    metallic: *metallic,
                    roughness: *roughness,
                    occlusion: *occlusion,
                    emissive: *emissive,
                    normal: fm::Surface::FLAT_NORMAL,
                    height: *height,
                }),
                LayerSource::TextureSet {
                    base_color,
                    metallic,
                    roughness,
                    emissive,
                    height_scale,
                    textures,
                    transform: t,
                    hex,
                } => fm::Source::TextureSet {
                    factors: fm::Factors {
                        base_color: *base_color,
                        metallic: *metallic,
                        roughness: *roughness,
                        emissive: *emissive,
                        height: *height_scale,
                    },
                    textures: set_textures(textures, images),
                    transform: transform(t),
                    hex: hex.map(|h| fm::HexTiling {
                        cells: h.cells,
                        sharpness: h.sharpness,
                        rotate: h.rotate,
                        seed: h.seed,
                    }),
                },
                LayerSource::Material { .. } => {
                    unreachable!("material sources are resolved before baking")
                }
            },
            mask: layer
                .mask
                .iter()
                .map(|m| match m {
                    LayerMask::Texture {
                        texture,
                        channel,
                        invert,
                        range,
                        transform: t,
                        combine: c,
                    } => fm::MaskOp {
                        input: fm::MaskInput::Texture {
                            image: &images[&texture.guid()],
                            transform: transform(t),
                            channel: channel.index(),
                            invert: *invert,
                            range: *range,
                        },
                        combine: combine(*c),
                    },
                    LayerMask::SourceAlpha { combine: c } => fm::MaskOp {
                        input: fm::MaskInput::SourceAlpha,
                        combine: combine(*c),
                    },
                    LayerMask::Constant { value, combine: c } => fm::MaskOp {
                        input: fm::MaskInput::Constant(*value),
                        combine: combine(*c),
                    },
                    LayerMask::Noise {
                        kind,
                        period,
                        octaves,
                        gain,
                        seed,
                        invert,
                        range,
                        combine: c,
                    } => fm::MaskOp {
                        input: fm::MaskInput::Noise {
                            noise: fm::Noise {
                                kind: match kind {
                                    NoiseType::Gradient => fm::NoiseKind::Gradient,
                                    NoiseType::Value => fm::NoiseKind::Value,
                                    NoiseType::Cellular => fm::NoiseKind::Cellular,
                                },
                                period: *period,
                                octaves: *octaves,
                                gain: *gain,
                                seed: *seed,
                            },
                            invert: *invert,
                            range: *range,
                        },
                        combine: combine(*c),
                    },
                    LayerMask::HeightBlend {
                        contrast,
                        offset,
                        combine: c,
                    } => fm::MaskOp {
                        input: fm::MaskInput::HeightBlend {
                            contrast: *contrast,
                            offset: *offset,
                        },
                        combine: combine(*c),
                    },
                })
                .collect(),
            opacity: layer.opacity,
            blend: fm::Blends {
                base_color: blend(layer.blend.base_color),
                metallic: blend(layer.blend.metallic),
                roughness: blend(layer.blend.roughness),
                occlusion: blend(layer.blend.occlusion),
                emissive: blend(layer.blend.emissive),
                height: blend(layer.blend.height),
                normal: match layer.blend.normal {
                    NormalBlendMode::Combine => fm::NormalBlend::Combine,
                    NormalBlendMode::Replace => fm::NormalBlend::Replace,
                    NormalBlendMode::PassThrough => fm::NormalBlend::PassThrough,
                },
            },
        })
        .collect();
    fm::Stack { base, layers }
}
