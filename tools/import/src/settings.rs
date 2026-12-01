//! Import settings: kept in the import record, edited by the user, reused on reimport.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use fe_cook::imported::TextureSlot;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A signed coordinate axis of the source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    PosX,
    NegX,
    PosY,
    NegY,
    PosZ,
    NegZ,
}

impl Axis {
    pub const fn vector(self) -> [f32; 3] {
        match self {
            Axis::PosX => [1.0, 0.0, 0.0],
            Axis::NegX => [-1.0, 0.0, 0.0],
            Axis::PosY => [0.0, 1.0, 0.0],
            Axis::NegY => [0.0, -1.0, 0.0],
            Axis::PosZ => [0.0, 0.0, 1.0],
            Axis::NegZ => [0.0, 0.0, -1.0],
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Axis::PosX => "+x",
            Axis::NegX => "-x",
            Axis::PosY => "+y",
            Axis::NegY => "-y",
            Axis::PosZ => "+z",
            Axis::NegZ => "-z",
        }
    }
}

impl fmt::Display for Axis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Axis {
    type Err = String;

    fn from_str(s: &str) -> Result<Axis, String> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "+x" | "x" => Axis::PosX,
            "-x" => Axis::NegX,
            "+y" | "y" => Axis::PosY,
            "-y" => Axis::NegY,
            "+z" | "z" => Axis::PosZ,
            "-z" => Axis::NegZ,
            _ => return Err(format!("'{s}' is not an axis (+x, -x, +y, -y, +z, -z)")),
        })
    }
}

impl Serialize for Axis {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for Axis {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Axis, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Where vertex normals come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NormalsMode {
    /// The source's normals; smooth normals are generated where it has none.
    Import,
    /// Always generate smooth (area-weighted) normals.
    Generate,
}

impl FromStr for NormalsMode {
    type Err = String;

    fn from_str(s: &str) -> Result<NormalsMode, String> {
        match s {
            "import" => Ok(NormalsMode::Import),
            "generate" => Ok(NormalsMode::Generate),
            _ => Err(format!("'{s}' is not a normals mode (import, generate)")),
        }
    }
}

/// Every setting of a model import. Field order is the canonical serialization order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportSettings {
    /// Metres per source unit.
    pub scale: f32,
    /// The source's up axis (becomes +Y).
    pub up: Axis,
    /// The direction the source's assets face (becomes −Z).
    pub forward: Axis,
    pub normals: NormalsMode,
    /// Bind image files next to the source by their name, e.g. `rock_normal.png` (see
    /// `textures::role_of`), to slots the source file leaves empty.
    pub discover_textures: bool,
    /// Explicit texture files per material slot name (`*` for every material), relative to
    /// the source file. They win over the source file and discovery.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub textures: BTreeMap<String, BTreeMap<TextureSlot, String>>,
    /// Mark the imported meshes for virtual geometry (M4).
    #[serde(default, skip_serializing_if = "is_false")]
    pub virtual_geometry: bool,
    /// Make the imported textures that can be virtual (square powers of two of 256 texels or
    /// more) virtual textures (M5). Off leaves each texture's own setting as it is.
    #[serde(default, skip_serializing_if = "is_false")]
    pub virtual_textures: bool,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

impl ImportSettings {
    /// The texture file set for `slot` of material `material`, if any.
    pub fn texture_override(&self, material: &str, slot: TextureSlot) -> Option<&str> {
        self.textures
            .get(material)
            .and_then(|m| m.get(&slot))
            .or_else(|| self.textures.get("*").and_then(|m| m.get(&slot)))
            .map(String::as_str)
    }
}

/// Settings given on the command line; they replace the stored ones and are kept.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsOverrides {
    pub scale: Option<f32>,
    pub up: Option<Axis>,
    pub forward: Option<Axis>,
    pub normals: Option<NormalsMode>,
    pub discover_textures: Option<bool>,
    /// `(material or "*", slot, file)`.
    pub textures: Vec<(String, TextureSlot, String)>,
    pub virtual_geometry: Option<bool>,
    pub virtual_textures: Option<bool>,
}

impl SettingsOverrides {
    pub fn apply(&self, settings: &mut ImportSettings) {
        if let Some(v) = self.scale {
            settings.scale = v;
        }
        if let Some(v) = self.up {
            settings.up = v;
        }
        if let Some(v) = self.forward {
            settings.forward = v;
        }
        if let Some(v) = self.normals {
            settings.normals = v;
        }
        if let Some(v) = self.virtual_geometry {
            settings.virtual_geometry = v;
        }
        if let Some(v) = self.virtual_textures {
            settings.virtual_textures = v;
        }
        if let Some(v) = self.discover_textures {
            settings.discover_textures = v;
        }
        for (material, slot, file) in &self.textures {
            settings
                .textures
                .entry(material.clone())
                .or_default()
                .insert(*slot, file.clone());
        }
    }

    /// Parses `--texture [MATERIAL:]SLOT=FILE`.
    pub fn parse_texture(spec: &str) -> Result<(String, TextureSlot, String), String> {
        let (target, file) = spec
            .split_once('=')
            .ok_or_else(|| format!("'{spec}' is not [MATERIAL:]SLOT=FILE"))?;
        let (material, slot) = target.rsplit_once(':').unwrap_or(("*", target));
        let slot = TextureSlot::from_name(slot).ok_or_else(|| {
            let names: Vec<&str> = TextureSlot::ALL.iter().map(|s| s.name()).collect();
            format!("'{slot}' is not a texture slot ({})", names.join(", "))
        })?;
        Ok((material.to_owned(), slot, file.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axes_and_texture_specs_parse() {
        assert_eq!("+Z".parse::<Axis>(), Ok(Axis::PosZ));
        assert_eq!("-x".parse::<Axis>(), Ok(Axis::NegX));
        assert!("w".parse::<Axis>().is_err());
        assert_eq!(
            SettingsOverrides::parse_texture("Base:normal=n.png"),
            Ok(("Base".into(), TextureSlot::Normal, "n.png".into()))
        );
        assert_eq!(
            SettingsOverrides::parse_texture("roughness=r.png"),
            Ok(("*".into(), TextureSlot::Roughness, "r.png".into()))
        );
        assert!(SettingsOverrides::parse_texture("gloss=g.png").is_err());
    }
}
