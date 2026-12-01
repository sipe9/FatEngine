//! Runtime mesh (cooked form): vertex streams, a triangle list and per-material submeshes.
//!
//! This is the simple path (M3) the renderer draws directly; virtual geometry (M4) adds a
//! cluster hierarchy cooked from the same intermediate mesh. Conventions follow D-016: metres,
//! Y up, counter-clockwise front faces, texture coordinates from the top left.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::Guid;
use crate::cooked::{self, CookedError, Magic};

/// Cooked mesh file extension.
pub const COOKED_EXTENSION: &str = "cmesh";
/// Cooked mesh magic.
pub const MAGIC: Magic = *b"FEMESH\0\0";
/// Cooked format version. Bump on any change to [`MeshAsset`]'s layout.
/// 2: optional virtual geometry (M4). 3: streamed virtual geometry pages in a page section
/// after the payload (M4.6).
pub const COOKED_VERSION: u32 = 3;

/// Axis-aligned bounds in mesh space, metres.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Aabb {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Aabb {
    /// Bounds of `points` (`None` if there are none).
    pub fn of(points: impl IntoIterator<Item = [f32; 3]>) -> Option<Aabb> {
        let mut points = points.into_iter();
        let first = points.next()?;
        let mut bounds = Aabb {
            min: first,
            max: first,
        };
        for p in points {
            bounds.grow(p);
        }
        Some(bounds)
    }

    pub fn grow(&mut self, p: [f32; 3]) {
        for axis in 0..3 {
            self.min[axis] = self.min[axis].min(p[axis]);
            self.max[axis] = self.max[axis].max(p[axis]);
        }
    }

    pub fn union(&self, other: &Aabb) -> Aabb {
        let mut out = *self;
        out.grow(other.min);
        out.grow(other.max);
        out
    }

    pub fn center(&self) -> [f32; 3] {
        [0, 1, 2].map(|a| (self.min[a] + self.max[a]) * 0.5)
    }

    /// The eight corners (bit 0 = x max, bit 1 = y max, bit 2 = z max).
    pub fn corners(&self) -> [[f32; 3]; 8] {
        core::array::from_fn(|i| {
            [
                if i & 1 == 0 { self.min[0] } else { self.max[0] },
                if i & 2 == 0 { self.min[1] } else { self.max[1] },
                if i & 4 == 0 { self.min[2] } else { self.max[2] },
            ]
        })
    }
}

/// Triangle-list indices; 16-bit whenever every index fits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Indices {
    U16(Vec<u16>),
    U32(Vec<u32>),
}

impl Indices {
    pub fn len(&self) -> usize {
        match self {
            Indices::U16(v) => v.len(),
            Indices::U32(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, i: usize) -> Option<u32> {
        match self {
            Indices::U16(v) => v.get(i).map(|&x| u32::from(x)),
            Indices::U32(v) => v.get(i).copied(),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.len()).filter_map(|i| self.get(i))
    }
}

/// A range of the index buffer drawn with one material.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshSubmesh {
    /// Material slot name from the source (debugging, material overrides by name).
    pub slot: String,
    pub material: Guid,
    pub first_index: u32,
    pub index_count: u32,
    pub bounds: Aabb,
}

/// A cooked mesh. Every present stream has `vertex_count` elements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshAsset {
    pub guid: Guid,
    pub name: String,
    pub bounds: Aabb,
    pub vertex_count: u32,
    pub positions: Vec<[f32; 3]>,
    /// Unit length.
    pub normals: Vec<[f32; 3]>,
    /// Unit tangent and bitangent sign (MikkTSpace); present whenever `uv0` is.
    pub tangents: Option<Vec<[f32; 4]>>,
    pub uv0: Option<Vec<[f32; 2]>>,
    pub uv1: Option<Vec<[f32; 2]>>,
    /// Linear RGBA.
    pub colors: Option<Vec<[f32; 4]>>,
    pub indices: Indices,
    pub submeshes: Vec<MeshSubmesh>,
    /// The cluster-LOD DAG (M4) when the mesh is virtual geometry; the streams above then hold
    /// its proxy mesh (a coarse cut, for ray tracing, physics and the non-virtual path).
    pub virtual_geometry: Option<crate::vgeo::VirtualGeometry>,
}

impl MeshAsset {
    /// Checks stream lengths, index ranges and submesh ranges.
    pub fn validate(&self) -> Result<(), String> {
        let n = self.vertex_count as usize;
        let streams = [
            ("positions", Some(self.positions.len())),
            ("normals", Some(self.normals.len())),
            ("tangents", self.tangents.as_ref().map(Vec::len)),
            ("uv0", self.uv0.as_ref().map(Vec::len)),
            ("uv1", self.uv1.as_ref().map(Vec::len)),
            ("colors", self.colors.as_ref().map(Vec::len)),
        ];
        for (name, len) in streams {
            if let Some(len) = len
                && len != n
            {
                return Err(format!("{name} has {len} elements, expected {n}"));
            }
        }
        if n == 0 || self.indices.is_empty() || !self.indices.len().is_multiple_of(3) {
            return Err("a mesh needs vertices and whole triangles".into());
        }
        if let Indices::U16(_) = self.indices
            && n > usize::from(u16::MAX) + 1
        {
            return Err("16-bit indices with more than 65536 vertices".into());
        }
        if self.indices.iter().any(|i| i as usize >= n) {
            return Err("index out of range".into());
        }
        if self.submeshes.is_empty() {
            return Err("a mesh needs at least one submesh".into());
        }
        for s in &self.submeshes {
            let end = u64::from(s.first_index) + u64::from(s.index_count);
            // A virtual mesh's proxy may not reach every material.
            let empty = s.index_count == 0 && self.virtual_geometry.is_none();
            if empty || end > self.indices.len() as u64 {
                return Err(format!("submesh '{}' range is invalid", s.slot));
            }
        }
        if let Some(vgeo) = &self.virtual_geometry {
            vgeo.validate(self.submeshes.len())
                .map_err(|e| format!("virtual geometry: {e}"))?;
        }
        Ok(())
    }
}

/// Encodes a cooked mesh with every page inline.
pub fn encode(mesh: &MeshAsset) -> Vec<u8> {
    encode_with_pages(mesh, &[])
}

/// Encodes a cooked mesh whose pages were split
/// ([`crate::vgeo::VirtualGeometry::split_streamed`]): the page section follows the payload.
pub fn encode_with_pages(mesh: &MeshAsset, page_section: &[u8]) -> Vec<u8> {
    let mut out = cooked::encode(&MAGIC, COOKED_VERSION, mesh);
    out.extend_from_slice(page_section);
    out
}

/// Where the page section is in a cooked mesh file of `file_len` bytes (an empty range when
/// it has none).
pub fn page_section(mesh: &MeshAsset, file_len: u64) -> std::ops::Range<u64> {
    let len = mesh.virtual_geometry.as_ref().map_or(0, |v| v.page_section);
    file_len.saturating_sub(len)..file_len
}

/// Decodes and validates a cooked mesh; a virtual mesh keeps its page section's bytes
/// ([`crate::vgeo::VirtualGeometry::section`]) for in-memory streaming.
pub fn decode(bytes: &[u8]) -> Result<MeshAsset, CookedError> {
    let mut mesh: MeshAsset = cooked::decode(&MAGIC, COOKED_VERSION, bytes)?;
    mesh.validate().map_err(CookedError::Payload)?;
    if let Some(vgeo) = &mut mesh.virtual_geometry
        && vgeo.page_section > 0
    {
        let start = bytes
            .len()
            .checked_sub(vgeo.page_section as usize)
            .ok_or(CookedError::Truncated)?;
        vgeo.section = Some(Arc::from(&bytes[start..]));
    }
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle() -> MeshAsset {
        let positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 2.0, 0.0]];
        let bounds = Aabb::of(positions.iter().copied()).unwrap();
        MeshAsset {
            guid: Guid::from_u128(1),
            name: "Tri".into(),
            bounds,
            vertex_count: 3,
            positions,
            normals: vec![[0.0, 0.0, 1.0]; 3],
            tangents: None,
            uv0: None,
            uv1: None,
            colors: None,
            indices: Indices::U16(vec![0, 1, 2]),
            submeshes: vec![MeshSubmesh {
                slot: "Default".into(),
                material: Guid::from_u128(2),
                first_index: 0,
                index_count: 3,
                bounds,
            }],
            virtual_geometry: None,
        }
    }

    #[test]
    fn round_trip_and_validation() {
        let mesh = triangle();
        assert_eq!(decode(&encode(&mesh)), Ok(mesh.clone()));
        assert_eq!(mesh.bounds.max, [1.0, 2.0, 0.0]);
        assert_eq!(mesh.bounds.center(), [0.5, 1.0, 0.0]);
        let mut bad = mesh.clone();
        bad.indices = Indices::U32(vec![0, 1, 3]);
        assert!(bad.validate().unwrap_err().contains("out of range"));
        let mut bad = mesh;
        bad.uv0 = Some(vec![[0.0; 2]; 2]);
        assert!(bad.validate().unwrap_err().contains("uv0"));
    }

    #[test]
    fn aabb_corners_and_union() {
        let a = Aabb {
            min: [0.0; 3],
            max: [1.0; 3],
        };
        let b = Aabb {
            min: [-1.0, 0.5, 0.5],
            max: [0.5, 3.0, 0.5],
        };
        let u = a.union(&b);
        assert_eq!(u.min, [-1.0, 0.0, 0.0]);
        assert_eq!(u.max, [1.0, 3.0, 1.0]);
        assert_eq!(a.corners()[0], [0.0; 3]);
        assert_eq!(a.corners()[7], [1.0; 3]);
        assert_eq!(a.corners()[2], [0.0, 1.0, 0.0]);
    }
}
