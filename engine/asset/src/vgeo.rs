//! Virtual geometry (cooked form, virtual-geometry.md): the cluster-LOD DAG of a mesh, ready
//! for the runtime. It travels inside the cooked mesh ([`crate::mesh::MeshAsset`]).
//!
//! - **Resident data** (small, always loaded): cluster records ([`VCluster`]: where the
//!   cluster's data lives, its culling and LOD spheres, its material and quantization), the
//!   groups, and a 4-wide BVH over the groups clusters are members of ([`BvhNode`]).
//! - **Pages** (~128 KiB, [`PAGE_SIZE`]): the vertex and index data of clusters, coarsest
//!   levels first. The first [`VirtualGeometry::root_pages`] pages hold every root cluster and
//!   stay resident; the rest stream (M4.6).
//! - **Streamed pages** (M4.6): a cooked mesh keeps only its root pages inline. The others are
//!   GDeflate streams, one per page, in a *page section* at the end of the cooked file
//!   ([`VirtualGeometry::streamed`] says where), read on demand through a [`PageSource`].
//!
//! **Cluster data in a page** (little endian, each section 4-byte aligned):
//! 1. positions: per vertex `q - q_min` per axis, bit-packed with the cluster's widths. The
//!    grid is the mesh's (`origin + q * step`), so vertices shared between clusters decode to
//!    the same positions and quantization cannot open cracks;
//! 2. normals: octahedral, 2 × `u16` per vertex;
//! 3. tangents (if present): octahedral 2 × 15 bits, the bitangent sign in bit 31;
//! 4. UVs (if present): 2 × `u16` per vertex across the cluster's UV range;
//! 5. triangles: 3 × `u8` local vertex indices each.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Page size the builder fills up to (bytes).
pub const PAGE_SIZE: usize = 128 * 1024;
/// Most vertices of a cluster (8-bit local indices).
pub const MAX_CLUSTER_VERTICES: u32 = 256;
/// Most triangles of a cluster.
pub const MAX_CLUSTER_TRIANGLES: u32 = 512;
/// No group / no node.
pub const NONE: u32 = u32::MAX;
/// BVH branching factor.
pub const BVH_WIDTH: usize = 4;

/// A sphere and the geometric error of what it bounds (mesh units). An infinite error never
/// passes a LOD test (the parent of root clusters).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LodSphere {
    pub center: [f32; 3],
    pub radius: f32,
    pub error: f32,
}

/// Which optional attributes a cluster stores.
pub mod attributes {
    pub const TANGENTS: u32 = 1;
    pub const UV0: u32 = 2;
}

/// A cluster's resident record.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VCluster {
    pub page: u32,
    /// Byte offset of the cluster's data in its page (4-byte aligned).
    pub offset: u32,
    pub vertex_count: u32,
    pub triangle_count: u32,
    /// Index into the mesh's submeshes.
    pub material: u32,
    /// DAG level: 0 is the source mesh.
    pub level: u32,
    /// The group this cluster is a member of ([`NONE`] for roots).
    pub group: u32,
    /// Tight culling sphere.
    pub bounds: [f32; 4],
    /// This cluster's LOD sphere and error.
    pub lod: LodSphere,
    /// Its group's (the parent's) LOD sphere and error; infinite for roots.
    pub parent_lod: LodSphere,
    /// Smallest grid position of the cluster's vertices.
    pub q_min: [u32; 3],
    /// Bits per axis of `q - q_min`.
    pub q_bits: [u8; 3],
    /// [`attributes`] flags.
    pub attributes: u32,
    /// UV range: `uv = uv_min + unorm16 * uv_scale`.
    pub uv_min: [f32; 2],
    pub uv_scale: [f32; 2],
}

/// A group of clusters simplified together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VGroup {
    pub level: u32,
    pub lod: LodSphere,
    /// Member clusters (drawn while the group's LOD is too coarse).
    pub members: Vec<u32>,
    /// Clusters the simplification produced.
    pub children: Vec<u32>,
}

/// A BVH node over cluster sets that share a parent (a group's members, or the roots).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BvhNode {
    /// Encloses every cluster's culling sphere below.
    pub bounds: [f32; 4],
    /// Encloses every parent LOD sphere below; `lod.error` is their largest error. If that
    /// error projects within the threshold, nothing below can be selected.
    pub lod: LodSphere,
    /// Child nodes ([`NONE`] when unused), or empty for a leaf.
    pub children: [u32; BVH_WIDTH],
    /// Leaf: a range of [`VirtualGeometry::bvh_clusters`].
    pub first_cluster: u32,
    pub cluster_count: u32,
}

impl BvhNode {
    pub fn is_leaf(&self) -> bool {
        self.cluster_count > 0
    }
}

/// A page of cluster data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub bytes: Vec<u8>,
}

/// Where a streamed page is in the page section, and how to check it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamedPage {
    /// Byte offset of its GDeflate stream in the page section.
    pub offset: u64,
    /// Stored (compressed) and page sizes in bytes.
    pub stored: u32,
    pub size: u32,
    /// [`page_hash`] of the page's bytes.
    pub hash: u64,
}

/// The hash streamed pages are checked with (FNV-1a, 64 bits): it catches damaged or stale
/// reads, it is not a security measure.
pub fn page_hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The completion of [`PageSource::read`]: the page's bytes or what went wrong.
pub type PageDone = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>;

/// Provides a virtual mesh's pages on demand (the runtime streams them into a GPU pool).
pub trait PageSource: Send + Sync + std::fmt::Debug {
    /// Starts reading page `page` (an index into the mesh's pages); `done` runs exactly once,
    /// on any thread, possibly before `read` returns.
    fn read(&self, page: u32, done: PageDone);
}

/// Pages held inline in the [`VirtualGeometry`] (meshes built in memory, tests).
#[derive(Debug, Clone)]
pub struct InlinePages(pub Arc<VirtualGeometry>);

impl PageSource for InlinePages {
    fn read(&self, page: u32, done: PageDone) {
        done(
            self.0
                .pages
                .get(page as usize)
                .map(|p| p.bytes.clone())
                .ok_or_else(|| format!("page {page} is not inline")),
        );
    }
}

/// The virtual geometry of a mesh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualGeometry {
    /// Position grid: `position = origin + q * step`.
    pub origin: [f32; 3],
    pub step: f32,
    pub clusters: Vec<VCluster>,
    pub groups: Vec<VGroup>,
    /// Node 0 is the root.
    pub bvh: Vec<BvhNode>,
    pub bvh_clusters: Vec<u32>,
    /// Every page, or (when pages stream) only the first `root_pages`.
    pub pages: Vec<Page>,
    /// The leading pages that hold every root cluster (always resident).
    pub root_pages: u32,
    /// Pages `pages.len()..` in the page section (empty when every page is inline).
    pub streamed: Vec<StreamedPage>,
    /// Length of the page section at the end of the cooked file (0: none).
    pub page_section: u64,
    /// The page section's bytes, when the cooked file was decoded from memory (not
    /// serialized; see [`crate::mesh::decode`]).
    #[serde(skip)]
    pub section: Option<Arc<[u8]>>,
    pub levels: u32,
    /// Triangles of the source mesh (level 0).
    pub source_triangles: u64,
}

/// A cluster decoded on the CPU (tests, tools, debug views).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DecodedCluster {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Option<Vec<[f32; 4]>>,
    pub uv0: Option<Vec<[f32; 2]>>,
    /// Local triangle list.
    pub indices: Vec<u32>,
}

/// A cluster's attributes before encoding.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClusterVertices<'a> {
    /// Grid positions.
    pub q: &'a [[u32; 3]],
    pub normals: &'a [[f32; 3]],
    pub tangents: Option<&'a [[f32; 4]]>,
    pub uv0: Option<&'a [[f32; 2]]>,
    pub indices: &'a [u32],
}

// ---------------------------------------------------------------------------------------------
// Octahedral encoding

fn sign_not_zero(v: f32) -> f32 {
    if v < 0.0 { -1.0 } else { 1.0 }
}

/// A unit vector to octahedral coordinates in `[-1, 1]²`.
pub fn oct_encode(n: [f32; 3]) -> [f32; 2] {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    if l1 <= 0.0 || !l1.is_finite() {
        return [0.0, 0.0];
    }
    let (x, y, z) = (n[0] / l1, n[1] / l1, n[2] / l1);
    if z >= 0.0 {
        [x, y]
    } else {
        [
            (1.0 - y.abs()) * sign_not_zero(x),
            (1.0 - x.abs()) * sign_not_zero(y),
        ]
    }
}

/// Octahedral coordinates back to a unit vector.
pub fn oct_decode(e: [f32; 2]) -> [f32; 3] {
    let z = 1.0 - e[0].abs() - e[1].abs();
    let (mut x, mut y) = (e[0], e[1]);
    if z < 0.0 {
        let (ox, oy) = (x, y);
        x = (1.0 - oy.abs()) * sign_not_zero(ox);
        y = (1.0 - ox.abs()) * sign_not_zero(oy);
    }
    let l = (x * x + y * y + z * z).sqrt();
    [x / l, y / l, z / l]
}

fn snorm(v: f32, bits: u32) -> u32 {
    let max = ((1u32 << (bits - 1)) - 1) as f32;
    let q = (v.clamp(-1.0, 1.0) * max).round() as i32;
    (q as u32) & ((1u32 << bits) - 1)
}

fn unsnorm(q: u32, bits: u32) -> f32 {
    let max = ((1u32 << (bits - 1)) - 1) as f32;
    let shift = 32 - bits;
    let signed = ((q << shift) as i32) >> shift;
    (signed as f32 / max).clamp(-1.0, 1.0)
}

// ---------------------------------------------------------------------------------------------
// Bit packing

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter<'_> {
    fn put(&mut self, value: u32, bits: u32) {
        if bits == 0 {
            return;
        }
        self.acc |= u64::from(value & ((1u64 << bits) - 1) as u32) << self.bits;
        self.bits += bits;
        while self.bits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(self) {
        if self.bits > 0 {
            self.out.push(self.acc as u8);
        }
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    acc: u64,
    bits: u32,
}

impl BitReader<'_> {
    fn get(&mut self, bits: u32) -> Option<u32> {
        if bits == 0 {
            return Some(0);
        }
        while self.bits < bits {
            let byte = *self.bytes.get(self.pos)?;
            self.pos += 1;
            self.acc |= u64::from(byte) << self.bits;
            self.bits += 8;
        }
        let v = (self.acc & ((1u64 << bits) - 1)) as u32;
        self.acc >>= bits;
        self.bits -= bits;
        Some(v)
    }
}

fn align4(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn bits_for(range: u32) -> u8 {
    (32 - range.leading_zeros()) as u8
}

/// Byte size of a cluster's data (for page packing).
pub fn encoded_size(vertex_count: u32, triangle_count: u32, q_bits: [u8; 3], attrs: u32) -> usize {
    let round4 = |n: usize| n.div_ceil(4) * 4;
    let v = vertex_count as usize;
    let bits: usize = q_bits.iter().map(|b| usize::from(*b)).sum();
    let mut size = round4((v * bits).div_ceil(8)) + v * 4;
    if attrs & attributes::TANGENTS != 0 {
        size += v * 4;
    }
    if attrs & attributes::UV0 != 0 {
        size += v * 4;
    }
    size + round4(triangle_count as usize * 3)
}

/// Fills a cluster record's quantization fields (`q_min`, `q_bits`, UV range, attribute
/// flags, counts) from its vertices.
pub fn describe_cluster(v: &ClusterVertices<'_>, cluster: &mut VCluster) {
    let mut lo = [u32::MAX; 3];
    let mut hi = [0u32; 3];
    for q in v.q {
        for k in 0..3 {
            lo[k] = lo[k].min(q[k]);
            hi[k] = hi[k].max(q[k]);
        }
    }
    if v.q.is_empty() {
        lo = [0; 3];
    }
    cluster.q_min = lo;
    cluster.q_bits = [0, 1, 2].map(|k| bits_for(hi[k].saturating_sub(lo[k])));
    cluster.vertex_count = v.q.len() as u32;
    cluster.triangle_count = (v.indices.len() / 3) as u32;
    cluster.attributes = 0;
    if v.tangents.is_some() {
        cluster.attributes |= attributes::TANGENTS;
    }
    cluster.uv_min = [0.0; 2];
    cluster.uv_scale = [0.0; 2];
    if let Some(uvs) = v.uv0 {
        cluster.attributes |= attributes::UV0;
        let mut ulo = [f32::INFINITY; 2];
        let mut uhi = [f32::NEG_INFINITY; 2];
        for uv in uvs {
            for k in 0..2 {
                ulo[k] = ulo[k].min(uv[k]);
                uhi[k] = uhi[k].max(uv[k]);
            }
        }
        cluster.uv_min = ulo;
        cluster.uv_scale = [0, 1].map(|k| (uhi[k] - ulo[k]) / 65535.0);
    }
}

/// Appends a cluster's data (described by [`describe_cluster`]) to `out`, 4-byte aligned.
pub fn encode_cluster(v: &ClusterVertices<'_>, cluster: &VCluster, out: &mut Vec<u8>) {
    align4(out);
    let mut w = BitWriter {
        out,
        acc: 0,
        bits: 0,
    };
    for q in v.q {
        for k in 0..3 {
            w.put(q[k] - cluster.q_min[k], u32::from(cluster.q_bits[k]));
        }
    }
    w.finish();
    align4(out);
    for n in v.normals {
        let e = oct_encode(*n);
        out.extend_from_slice(&(snorm(e[0], 16) as u16).to_le_bytes());
        out.extend_from_slice(&(snorm(e[1], 16) as u16).to_le_bytes());
    }
    if let Some(tangents) = v.tangents {
        for t in tangents {
            let e = oct_encode([t[0], t[1], t[2]]);
            let word = snorm(e[0], 15) | (snorm(e[1], 15) << 15) | (u32::from(t[3] < 0.0) << 31);
            out.extend_from_slice(&word.to_le_bytes());
        }
    }
    if let Some(uvs) = v.uv0 {
        for uv in uvs {
            for k in 0..2 {
                let q = if cluster.uv_scale[k] > 0.0 {
                    ((uv[k] - cluster.uv_min[k]) / cluster.uv_scale[k])
                        .round()
                        .clamp(0.0, 65535.0)
                } else {
                    0.0
                };
                out.extend_from_slice(&(q as u16).to_le_bytes());
            }
        }
    }
    out.extend(v.indices.iter().map(|i| *i as u8));
    align4(out);
}

/// Where the camera is (mesh space) and how sizes become pixels: `projection_scale` is
/// `viewport height / (2 tan(fov_y / 2))`. For a scaled instance the position is the camera
/// in mesh space and the scale stays as it is: mesh-space distances already shrink by the
/// instance scale while errors stay in mesh units (`error · s / (distance_world − radius · s)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LodView {
    pub position: [f32; 3],
    pub projection_scale: f32,
}

/// `lod`'s error projected to pixels (infinite for an infinite error).
pub fn projected_error(lod: &LodSphere, view: &LodView) -> f32 {
    if lod.error.is_infinite() {
        return f32::INFINITY;
    }
    let d: f32 = (0..3)
        .map(|k| (lod.center[k] - view.position[k]).powi(2))
        .sum::<f32>()
        .sqrt();
    lod.error / (d - lod.radius).max(1e-6) * view.projection_scale
}

impl VirtualGeometry {
    /// Pages in all, inline and streamed.
    pub fn page_count(&self) -> usize {
        self.pages.len() + self.streamed.len()
    }

    /// Size in bytes of page `page`.
    pub fn page_size(&self, page: usize) -> Option<usize> {
        match self.pages.get(page) {
            Some(p) => Some(p.bytes.len()),
            None => self
                .streamed
                .get(page - self.pages.len())
                .map(|s| s.size as usize),
        }
    }

    /// Moves every page after the root pages into a page section, each compressed on its own
    /// by `compress`; returns the section (to append to the cooked file). No-op (an empty
    /// section) when there is nothing to stream.
    pub fn split_streamed(
        &mut self,
        compress: impl Fn(&[u8]) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<u8>, String> {
        if !self.streamed.is_empty() {
            return Err("pages already split".into());
        }
        let mut section = Vec::new();
        for page in self.pages.drain(self.root_pages as usize..) {
            let stored = compress(&page.bytes)?;
            self.streamed.push(StreamedPage {
                offset: section.len() as u64,
                stored: stored.len() as u32,
                size: page.bytes.len() as u32,
                hash: page_hash(&page.bytes),
            });
            section.extend_from_slice(&stored);
        }
        self.page_section = section.len() as u64;
        Ok(section)
    }

    /// Whether cluster `c` is drawn at threshold `tau` pixels: its own error is within it and
    /// its parent's is not (the runtime's per-cluster test).
    pub fn selected(&self, c: &VCluster, view: &LodView, tau: f32) -> bool {
        let parent_too_coarse =
            c.parent_lod.error.is_infinite() || projected_error(&c.parent_lod, view) > tau;
        projected_error(&c.lod, view) <= tau && parent_too_coarse
    }

    /// The clusters drawn at `tau`, testing every cluster (reference).
    pub fn select_flat(&self, view: &LodView, tau: f32) -> Vec<u32> {
        (0..self.clusters.len() as u32)
            .filter(|c| self.selected(&self.clusters[*c as usize], view, tau))
            .collect()
    }

    /// The clusters drawn at `tau`, through the BVH: a node whose parents' error already
    /// projects within `tau` holds nothing to draw. Same result as [`Self::select_flat`].
    pub fn select_bvh(&self, view: &LodView, tau: f32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut stack = vec![0u32];
        while let Some(n) = stack.pop() {
            let node = &self.bvh[n as usize];
            if !node.lod.error.is_infinite() && projected_error(&node.lod, view) <= tau {
                continue;
            }
            if node.is_leaf() {
                let range =
                    node.first_cluster as usize..(node.first_cluster + node.cluster_count) as usize;
                out.extend(
                    self.bvh_clusters[range]
                        .iter()
                        .copied()
                        .filter(|c| self.selected(&self.clusters[*c as usize], view, tau)),
                );
            } else {
                stack.extend(node.children.iter().copied().filter(|c| *c != NONE));
            }
        }
        out.sort_unstable();
        out
    }

    /// Decodes a cluster's data from its page.
    pub fn decode_cluster(&self, index: u32) -> Result<DecodedCluster, String> {
        let c = self
            .clusters
            .get(index as usize)
            .ok_or_else(|| format!("no cluster {index}"))?;
        let page = self
            .pages
            .get(c.page as usize)
            .ok_or_else(|| format!("cluster {index}: page {} is not inline", c.page))?;
        let size = encoded_size(c.vertex_count, c.triangle_count, c.q_bits, c.attributes);
        let start = c.offset as usize;
        let bytes = page
            .bytes
            .get(start..start + size)
            .ok_or_else(|| format!("cluster {index}: data outside its page"))?;
        let v = c.vertex_count as usize;
        let mut out = DecodedCluster::default();
        let mut r = BitReader {
            bytes,
            pos: 0,
            acc: 0,
            bits: 0,
        };
        for _ in 0..v {
            let mut p = [0.0f32; 3];
            for k in 0..3 {
                let d = r
                    .get(u32::from(c.q_bits[k]))
                    .ok_or_else(|| format!("cluster {index}: truncated positions"))?;
                p[k] = self.origin[k] + (c.q_min[k] + d) as f32 * self.step;
            }
            out.positions.push(p);
        }
        let mut at = r.pos.div_ceil(4) * 4;
        let u16_at = |at: usize| u32::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
        for _ in 0..v {
            out.normals.push(oct_decode([
                unsnorm(u16_at(at), 16),
                unsnorm(u16_at(at + 2), 16),
            ]));
            at += 4;
        }
        if c.attributes & attributes::TANGENTS != 0 {
            let mut tangents = Vec::with_capacity(v);
            for _ in 0..v {
                let word =
                    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                let t = oct_decode([
                    unsnorm(word & 0x7fff, 15),
                    unsnorm((word >> 15) & 0x7fff, 15),
                ]);
                let sign = if word >> 31 != 0 { -1.0 } else { 1.0 };
                tangents.push([t[0], t[1], t[2], sign]);
                at += 4;
            }
            out.tangents = Some(tangents);
        }
        if c.attributes & attributes::UV0 != 0 {
            let mut uvs = Vec::with_capacity(v);
            for _ in 0..v {
                uvs.push([
                    c.uv_min[0] + u16_at(at) as f32 * c.uv_scale[0],
                    c.uv_min[1] + u16_at(at + 2) as f32 * c.uv_scale[1],
                ]);
                at += 4;
            }
            out.uv0 = Some(uvs);
        }
        out.indices = bytes[at..at + c.triangle_count as usize * 3]
            .iter()
            .map(|b| u32::from(*b))
            .collect();
        Ok(out)
    }

    /// Checks references, ranges and the layout of every cluster in its page.
    pub fn validate(&self, submeshes: usize) -> Result<(), String> {
        if !(self.step.is_finite() && self.step > 0.0) {
            return Err(format!("position step {} is not positive", self.step));
        }
        if self.clusters.is_empty() || self.bvh.is_empty() {
            return Err("no clusters or no BVH".into());
        }
        if self.root_pages as usize > self.pages.len() {
            return Err("more root pages than pages".into());
        }
        if !self.streamed.is_empty() && self.pages.len() != self.root_pages as usize {
            return Err("streamed pages, but inline pages beyond the root pages".into());
        }
        let mut end = 0u64;
        for (i, s) in self.streamed.iter().enumerate() {
            if s.offset != end || s.size as usize > PAGE_SIZE || s.stored == 0 {
                return Err(format!("streamed page {i}: bad location or size"));
            }
            end += u64::from(s.stored);
        }
        if end != self.page_section {
            return Err("the page section does not match the streamed pages".into());
        }
        for (i, c) in self.clusters.iter().enumerate() {
            let page_size = self
                .page_size(c.page as usize)
                .ok_or_else(|| format!("cluster {i}: no page {}", c.page))?;
            let size = encoded_size(c.vertex_count, c.triangle_count, c.q_bits, c.attributes);
            if !c.offset.is_multiple_of(4) || c.offset as usize + size > page_size {
                return Err(format!("cluster {i}: data outside its page"));
            }
            if c.vertex_count == 0
                || c.vertex_count > MAX_CLUSTER_VERTICES
                || c.triangle_count == 0
                || c.triangle_count > MAX_CLUSTER_TRIANGLES
                || c.q_bits.iter().any(|b| *b > 32)
            {
                return Err(format!("cluster {i}: bad counts or widths"));
            }
            if c.material as usize >= submeshes {
                return Err(format!("cluster {i}: material {} out of range", c.material));
            }
            if c.group != NONE && c.group as usize >= self.groups.len() {
                return Err(format!("cluster {i}: group {} out of range", c.group));
            }
            if c.group == NONE && (c.page as usize) >= self.root_pages as usize {
                return Err(format!("root cluster {i} is outside the root pages"));
            }
        }
        let n = self.clusters.len() as u32;
        for (g, group) in self.groups.iter().enumerate() {
            if group.members.iter().chain(&group.children).any(|c| *c >= n) {
                return Err(format!("group {g}: cluster out of range"));
            }
        }
        for (i, node) in self.bvh.iter().enumerate() {
            if node.is_leaf() {
                let end = node.first_cluster as usize + node.cluster_count as usize;
                if end > self.bvh_clusters.len() {
                    return Err(format!("BVH node {i}: clusters out of range"));
                }
            } else if node
                .children
                .iter()
                .any(|c| *c != NONE && (*c as usize >= self.bvh.len() || *c as usize <= i))
            {
                return Err(format!("BVH node {i}: child out of range"));
            }
        }
        if self.bvh_clusters.iter().any(|c| *c >= n) {
            return Err("BVH cluster out of range".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn octahedral_round_trips_within_a_hair() {
        let mut worst = 0.0f32;
        for i in 0..64 {
            for j in 0..32 {
                let (phi, theta) = (i as f32 * 0.1, j as f32 * 0.1 - 1.5);
                let n = [
                    theta.cos() * phi.cos(),
                    theta.sin(),
                    theta.cos() * phi.sin(),
                ];
                let e = oct_encode(n);
                let d = oct_decode([unsnorm(snorm(e[0], 16), 16), unsnorm(snorm(e[1], 16), 16)]);
                let dot: f32 = (0..3).map(|k| n[k] * d[k]).sum();
                worst = worst.max(dot.clamp(-1.0, 1.0).acos());
            }
        }
        assert!(worst < 1e-3, "worst angle {worst} rad");
    }

    #[test]
    fn a_cluster_round_trips() {
        let q = [[10, 20, 30], [11, 20, 300], [10, 21, 31], [4000, 20, 30]];
        let normals = [
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0],
            [0.6, 0.0, -0.8],
            [-1.0, 0.0, 0.0],
        ];
        let tangents = [
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, -1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, -1.0, -1.0],
        ];
        let uvs = [[0.0, 0.0], [1.0, 0.25], [0.5, 2.0], [-1.0, 0.0]];
        let indices = [0, 1, 2, 2, 1, 3];
        let v = ClusterVertices {
            q: &q,
            normals: &normals,
            tangents: Some(&tangents),
            uv0: Some(&uvs),
            indices: &indices,
        };
        let mut cluster = VCluster {
            page: 0,
            offset: 0,
            vertex_count: 0,
            triangle_count: 0,
            material: 0,
            level: 0,
            group: NONE,
            bounds: [0.0; 4],
            lod: LodSphere {
                center: [0.0; 3],
                radius: 1.0,
                error: 0.0,
            },
            parent_lod: LodSphere {
                center: [0.0; 3],
                radius: 1.0,
                error: f32::INFINITY,
            },
            q_min: [0; 3],
            q_bits: [0; 3],
            attributes: 0,
            uv_min: [0.0; 2],
            uv_scale: [0.0; 2],
        };
        describe_cluster(&v, &mut cluster);
        assert_eq!(cluster.q_min, [10, 20, 30]);
        assert_eq!(cluster.q_bits, [12, 1, 9]);
        let mut page = vec![0xAA, 0xBB]; // a cluster never starts unaligned
        encode_cluster(&v, &cluster, &mut page);
        cluster.offset = 4;
        assert_eq!(
            page.len() - 4,
            encoded_size(4, 2, cluster.q_bits, cluster.attributes)
        );
        let vg = VirtualGeometry {
            origin: [1.0, 2.0, 3.0],
            step: 0.5,
            clusters: vec![cluster],
            groups: Vec::new(),
            bvh: vec![BvhNode {
                bounds: [0.0; 4],
                lod: cluster.parent_lod,
                children: [NONE; BVH_WIDTH],
                first_cluster: 0,
                cluster_count: 1,
            }],
            bvh_clusters: vec![0],
            pages: vec![Page { bytes: page }],
            root_pages: 1,
            streamed: Vec::new(),
            page_section: 0,
            section: None,
            levels: 1,
            source_triangles: 2,
        };
        vg.validate(1).expect("valid");
        let d = vg.decode_cluster(0).expect("decode");
        for (k, q) in q.iter().enumerate() {
            let expect = [0, 1, 2].map(|a| vg.origin[a] + q[a] as f32 * vg.step);
            assert_eq!(d.positions[k], expect, "positions are exact on the grid");
            let dot: f32 = (0..3).map(|a| d.normals[k][a] * normals[k][a]).sum();
            assert!(dot > 0.9999);
        }
        let t = d.tangents.as_ref().expect("tangents");
        assert_eq!(
            t.iter().map(|t| t[3]).collect::<Vec<_>>(),
            [1.0, -1.0, 1.0, -1.0]
        );
        for (k, uv) in d.uv0.as_ref().expect("uvs").iter().enumerate() {
            assert!((uv[0] - uvs[k][0]).abs() < 1e-4 && (uv[1] - uvs[k][1]).abs() < 1e-4);
        }
        assert_eq!(d.indices, indices);
        // Damage is caught, never a panic.
        let mut bad = vg.clone();
        bad.clusters[0].offset = 8;
        assert!(bad.validate(1).is_err() && bad.decode_cluster(0).is_err());
        assert!(vg.validate(0).is_err(), "material out of range");
    }

    #[test]
    fn pages_split_into_a_section() {
        let page = |n: u8| Page { bytes: vec![n; 64] };
        let mut vg = VirtualGeometry {
            origin: [0.0; 3],
            step: 1.0,
            clusters: Vec::new(),
            groups: Vec::new(),
            bvh: Vec::new(),
            bvh_clusters: Vec::new(),
            pages: vec![page(1), page(2), page(3)],
            root_pages: 1,
            streamed: Vec::new(),
            page_section: 0,
            section: None,
            levels: 1,
            source_triangles: 0,
        };
        // A stand-in compressor: the first and last byte.
        let section = vg
            .split_streamed(|b| Ok(vec![b[0], b[b.len() - 1]]))
            .expect("split");
        assert_eq!(section, [2, 2, 3, 3]);
        assert_eq!((vg.pages.len(), vg.page_count()), (1, 3));
        assert_eq!(vg.streamed[1].offset, 2);
        assert_eq!(vg.streamed[1].hash, page_hash(&[3; 64]));
        assert_eq!(vg.page_size(2), Some(64));
        assert_eq!(vg.page_section, 4);
        assert!(vg.split_streamed(|b| Ok(b.to_vec())).is_err(), "only once");
        assert_ne!(page_hash(b"a"), page_hash(b"b"));
    }
}
