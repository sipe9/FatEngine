//! The `.fpak` writer (`fe-cook pak`): a cooked content directory (manifest + loose cooked
//! files) → one container. The format and reader are `fe_io::pak`.
//!
//! - **Deterministic:** chunks in manifest order (the manifest first), each compressed on its own
//!   (in parallel, which does not change the bytes), the TOC sorted by GUID. The same content and
//!   options give the same file.
//! - **Compression:** zstd per chunk; a chunk that does not shrink by at least
//!   [`MIN_SAVING`] is stored, so readers do not pay to decompress incompressible data.
//! - **Patches:** with a base container, only assets whose bytes differ from the base (or are new)
//!   are written, with the complete new manifest; mounted at a higher priority, the patch
//!   overrides the base.
//! - The file is written next to its destination and renamed into place, so a failed write never
//!   leaves a truncated container.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use fe_asset::Guid;
use fe_asset::manifest::ContentManifest;
use fe_io::pak::{
    self, ALIGNMENT, Compression, ENTRY_SIZE, Entry, HEADER_SIZE, Header, MANIFEST_KIND,
};

use crate::CookError;

/// Default zstd level: a good ratio at a few hundred MB/s on one core.
pub const DEFAULT_LEVEL: i32 = 9;
/// A chunk is stored uncompressed unless zstd saves at least this fraction.
pub const MIN_SAVING: f64 = 0.03;

/// How to write a container.
#[derive(Debug, Clone)]
pub struct PakOptions {
    /// Mount priority (higher wins); patches above their base.
    pub priority: u32,
    /// zstd level (1–22).
    pub level: i32,
    /// Write only what differs from this container (a patch).
    pub base: Option<PathBuf>,
    /// GDeflate (DirectStorage GPU decompression) instead of zstd for GPU-bound chunks:
    /// textures and meshes. On by default: it loads faster on both I/O backends (SampleGame's
    /// `Meshes` map: 76 ms vs 83 ms on I/O threads) for ~9% more bytes.
    pub gpu_compression: bool,
}

impl Default for PakOptions {
    fn default() -> PakOptions {
        PakOptions {
            priority: 0,
            level: DEFAULT_LEVEL,
            base: None,
            gpu_compression: true,
        }
    }
}

/// What [`write_pak`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PakReport {
    /// Asset chunks written (the manifest chunk not counted).
    pub assets: usize,
    /// Assets left out because the base has identical bytes.
    pub unchanged: usize,
    /// Chunks stored uncompressed.
    pub stored: usize,
    /// Uncompressed bytes of the written chunks.
    pub bytes_in: u64,
    /// Size of the container.
    pub file_size: u64,
}

/// One chunk to write.
struct Item {
    guid: Guid,
    kind: u8,
    bytes: Vec<u8>,
}

/// One chunk ready to lay out.
struct Packed {
    guid: Guid,
    kind: u8,
    compression: Compression,
    stored: Vec<u8>,
    size: u64,
    hash: [u8; 32],
}

/// Whether a chunk of this kind goes to the GPU (GDeflate when `gpu_compression` is on).
fn gpu_bound(kind: u8) -> bool {
    kind == pak::kind_code(fe_asset::manifest::AssetKind::Texture)
        || kind == pak::kind_code(fe_asset::manifest::AssetKind::Mesh)
}

/// Whether a chunk must stay uncompressed in the container: a virtual mesh with a page section
/// or a virtual texture with a tile section (their pages and tiles are compressed one by one
/// and read on demand at an offset into the chunk).
fn read_in_place(item: &Item) -> bool {
    use fe_asset::manifest::AssetKind;
    if item.kind == pak::kind_code(AssetKind::Mesh) {
        fe_asset::mesh::decode(&item.bytes)
            .is_ok_and(|m| m.virtual_geometry.is_some_and(|v| v.page_section > 0))
    } else if item.kind == pak::kind_code(AssetKind::Texture) {
        fe_asset::texture::decode(&item.bytes)
            .is_ok_and(|t| t.virtual_texture.is_some_and(|v| v.tile_section > 0))
    } else {
        false
    }
}

fn pack(item: &Item, level: i32, gpu_compression: bool) -> Result<Packed, String> {
    let hash = *blake3::hash(&item.bytes).as_bytes();
    if read_in_place(item) {
        return Ok(Packed {
            guid: item.guid,
            kind: item.kind,
            compression: Compression::Stored,
            stored: item.bytes.clone(),
            size: item.bytes.len() as u64,
            hash,
        });
    }
    let gdeflate = gpu_compression
        && gpu_bound(item.kind)
        && !item.bytes.is_empty()
        && item.bytes.len() <= fe_io::gdeflate::MAX_SIZE;
    let (method, compressed) = if gdeflate {
        let level = level.clamp(1, 12);
        (
            Compression::GDeflate,
            fe_io::gdeflate::compress(&item.bytes, level)?,
        )
    } else {
        let bytes = zstd::bulk::compress(&item.bytes, level).map_err(|e| e.to_string())?;
        (Compression::Zstd, bytes)
    };
    let worth_it = (compressed.len() as f64) <= item.bytes.len() as f64 * (1.0 - MIN_SAVING);
    let (compression, stored) = if worth_it {
        (method, compressed)
    } else {
        (Compression::Stored, item.bytes.clone())
    };
    Ok(Packed {
        guid: item.guid,
        kind: item.kind,
        compression,
        stored,
        size: item.bytes.len() as u64,
        hash,
    })
}

/// Compresses every item on all cores; the result is in item order (thread timing does not
/// matter: each chunk is compressed on its own).
fn pack_all(items: &[Item], level: i32, gpu_compression: bool) -> Result<Vec<Packed>, String> {
    let next = AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<Result<Packed, String>>>> =
        items.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(items.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let packed = pack(item, level, gpu_compression);
                    *results[i]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(packed);
                }
            });
        }
    });
    results
        .into_iter()
        .map(|r| {
            r.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .expect("every item packed")
        })
        .collect()
}

fn align(offset: u64) -> u64 {
    offset.next_multiple_of(ALIGNMENT)
}

/// Writes the container of `content_dir` (a cooked output: `manifest.toml` and the files it
/// lists) to `out`.
pub fn write_pak(
    content_dir: &Path,
    out: &Path,
    options: &PakOptions,
) -> Result<PakReport, CookError> {
    fe_core::profile_scope!("write pak");
    let manifest = ContentManifest::load(content_dir)
        .map_err(|e| CookError::invalid(content_dir, e.to_string()))?;
    let base = match &options.base {
        Some(path) => {
            Some(fe_io::PakFile::open(path).map_err(|e| CookError::invalid(path, e.to_string()))?)
        }
        None => None,
    };
    let mut items = vec![Item {
        guid: Guid::NIL,
        kind: MANIFEST_KIND,
        bytes: manifest.to_toml().into_bytes(),
    }];
    let mut unchanged = 0;
    for asset in &manifest.assets {
        if asset.file.starts_with(['/', '\\']) || asset.file.split('/').any(|p| p == "..") {
            return Err(CookError::invalid(
                content_dir,
                format!(
                    "manifest entry '{}' escapes the content directory",
                    asset.file
                ),
            ));
        }
        if asset.guid.is_nil() {
            return Err(CookError::invalid(content_dir, "an asset has the nil GUID"));
        }
        let path = content_dir.join(&asset.file);
        let bytes = std::fs::read(&path).map_err(|e| CookError::io(&path, e))?;
        let kind = pak::kind_code(asset.kind);
        if let Some(base) = &base
            && base.find(asset.guid).is_some_and(|e| {
                e.kind == kind
                    && e.size == bytes.len() as u64
                    && e.hash == *blake3::hash(&bytes).as_bytes()
            })
        {
            unchanged += 1;
            continue;
        }
        items.push(Item {
            guid: asset.guid,
            kind,
            bytes,
        });
    }
    let packed = pack_all(&items, options.level, options.gpu_compression)
        .map_err(|e| CookError::invalid(out, e))?;

    // Layout: header block, chunks (aligned, in item order), TOC (aligned).
    let mut entries = Vec::with_capacity(packed.len());
    let mut offset = align(HEADER_SIZE as u64);
    for p in &packed {
        entries.push(Entry {
            guid: p.guid,
            kind: p.kind,
            compression: p.compression,
            offset,
            stored_size: p.stored.len() as u64,
            size: p.size,
            hash: p.hash,
        });
        offset = align(offset + p.stored.len() as u64);
    }
    let toc_offset = offset;
    let mut sorted = entries.clone();
    sorted.sort_by(|a, b| a.guid.as_bytes().cmp(b.guid.as_bytes()));
    if sorted.windows(2).any(|w| w[0].guid == w[1].guid) {
        return Err(CookError::invalid(
            content_dir,
            "the manifest lists a GUID twice",
        ));
    }
    let mut toc = Vec::with_capacity(sorted.len() * ENTRY_SIZE);
    for e in &sorted {
        toc.extend_from_slice(&pak::encode_entry(e));
    }
    let header = Header {
        priority: options.priority,
        alignment: ALIGNMENT as u32,
        entry_count: sorted.len() as u32,
        toc_offset,
        toc_hash: *blake3::hash(&toc).as_bytes(),
    };

    let file_size = toc_offset + toc.len() as u64;
    let mut bytes = vec![0u8; file_size as usize];
    bytes[..HEADER_SIZE].copy_from_slice(&pak::encode_header(&header));
    for (p, e) in packed.iter().zip(&entries) {
        let at = e.offset as usize;
        bytes[at..at + p.stored.len()].copy_from_slice(&p.stored);
    }
    bytes[toc_offset as usize..].copy_from_slice(&toc);

    let dir = out.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| CookError::io(dir, e))?;
    let name = out
        .file_name()
        .map_or_else(|| "out".into(), |n| n.to_string_lossy().into_owned());
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|e| CookError::io(&tmp, e))?;
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        CookError::io(out, e)
    })?;
    Ok(PakReport {
        assets: packed.len() - 1,
        unchanged,
        stored: packed
            .iter()
            .filter(|p| p.compression == Compression::Stored)
            .count(),
        bytes_in: packed.iter().map(|p| p.size).sum(),
        file_size,
    })
}
