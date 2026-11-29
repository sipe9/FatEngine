//! Images: probing (container, size, pixel format) and texture roles by file name.

use std::io::Cursor;

use fe_cook::imported::{ImageContainer, ImageInfo, TextureSlot};
use image::{ColorType, ImageDecoder, ImageFormat, ImageReader};

/// Image file extensions the importers read.
pub const IMAGE_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "tga"];

pub fn is_image_file(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Reads an image's header. `name` gives the container when the bytes cannot (TGA).
pub fn probe(bytes: &[u8], name: &str) -> Result<ImageInfo, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let is_tga = name.to_ascii_lowercase().ends_with(".tga");
    if reader.format().is_none() && is_tga {
        reader.set_format(ImageFormat::Tga);
    }
    let container = match reader.format() {
        Some(ImageFormat::Png) => ImageContainer::Png,
        Some(ImageFormat::Jpeg) => ImageContainer::Jpeg,
        Some(ImageFormat::Tga) => ImageContainer::Tga,
        Some(other) => return Err(format!("{other:?} images are not supported")),
        None => return Err("not a PNG, JPEG or TGA image".into()),
    };
    let decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (width, height) = decoder.dimensions();
    let (channels, bits) = match decoder.color_type() {
        ColorType::L8 => (1, 8),
        ColorType::La8 => (2, 8),
        ColorType::Rgb8 => (3, 8),
        ColorType::Rgba8 => (4, 8),
        ColorType::L16 => (1, 16),
        ColorType::La16 => (2, 16),
        ColorType::Rgb16 => (3, 16),
        ColorType::Rgba16 => (4, 16),
        other => return Err(format!("{other:?} pixels are not supported")),
    };
    Ok(ImageInfo {
        container,
        width,
        height,
        channels,
        bits,
    })
}

/// A texture role from a file name's last `_` part: `rock_albedo.png` → base color. The
/// second value ranks alternatives for the same slot (lower wins): `albedo` beats `color`.
pub fn role_of(file_name: &str) -> Option<(TextureSlot, u8)> {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    let last = stem
        .rsplit(['_', '-', ' '])
        .next()
        .unwrap_or(stem)
        .to_ascii_lowercase();
    Some(match last.as_str() {
        "albedo" => (TextureSlot::BaseColor, 0),
        "basecolor" | "basecolour" => (TextureSlot::BaseColor, 1),
        "color" | "colour" => (TextureSlot::BaseColor, 2),
        "diffuse" | "diff" => (TextureSlot::BaseColor, 3),
        "normal" | "normals" | "nrm" | "nor" => (TextureSlot::Normal, 0),
        "roughness" | "rough" => (TextureSlot::Roughness, 0),
        "metallic" | "metalness" | "metal" => (TextureSlot::Metallic, 0),
        "ao" | "occlusion" | "ambientocclusion" => (TextureSlot::Occlusion, 0),
        "emissive" | "emission" => (TextureSlot::Emissive, 0),
        "specular" | "spec" => (TextureSlot::Specular, 0),
        "height" | "displacement" | "disp" => (TextureSlot::Height, 0),
        _ => return None,
    })
}

/// The part of a file name before its role (`Base_normal.png` → `Base`), to scope a texture to
/// the material of that name.
pub fn scope_of(file_name: &str) -> &str {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    stem.rsplit_once(['_', '-', ' '])
        .map_or("", |(scope, _)| scope)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_come_from_the_last_name_part() {
        assert_eq!(
            role_of("helmet_color.png"),
            Some((TextureSlot::BaseColor, 2))
        );
        assert_eq!(
            role_of("suit_albedo.png"),
            Some((TextureSlot::BaseColor, 0))
        );
        assert_eq!(role_of("suit_normal.png"), Some((TextureSlot::Normal, 0)));
        assert_eq!(role_of("suit_ao.png"), Some((TextureSlot::Occlusion, 0)));
        // Variants are not roles: they are picked explicitly.
        assert_eq!(role_of("suit_normal_flipped.png"), None);
        assert_eq!(role_of("suit_cavity_fine.png"), None);
        assert_eq!(scope_of("Base_normal.png"), "Base");
        assert_eq!(scope_of("normal.png"), "");
        assert!(is_image_file("A.PNG") && !is_image_file("a.obj"));
    }
}
