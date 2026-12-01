//! Streamed virtual geometry pages (virtual-geometry.md, M4.6) and virtual texture tiles
//! (virtual-texturing.md, M5.1): [`PageSource`]s for the streams a cooked mesh keeps in its
//! page section ([`fe_asset::vgeo::VirtualGeometry::streamed`]) and a cooked texture in its
//! tile section ([`fe_asset::texture::VirtualTexture::tiles`]).
//!
//! - [`FilePages`]: reads each page in place from the cooked file (a loose file or a stored
//!   container chunk, [`crate::AssetSource::in_place`]) through the [`IoScheduler`]. Backends
//!   that decompress GDeflate (DirectStorage) return the page; otherwise it is decompressed on
//!   the I/O thread.
//! - [`SectionPages`]: decompresses pages from the page section kept in memory (meshes cooked
//!   on the fly in editor builds).
//!
//! Every page is checked against its hash, so a damaged or stale file never reaches the GPU.

use std::sync::Arc;

use fe_asset::texture::TextureAsset;
use fe_asset::vgeo::{PageDone, PageSource, StreamedPage, VirtualGeometry, page_hash};

use crate::sched::{IoFile, IoPriority, IoScheduler, ReadRequest};
use crate::source::InPlace;

/// Decompresses and checks a streamed page's stored bytes.
fn finish(
    page: u32,
    info: &StreamedPage,
    stored: Vec<u8>,
    decompressed: bool,
) -> Result<Vec<u8>, String> {
    let bytes = if decompressed {
        stored
    } else {
        crate::gdeflate::decompress(&stored, info.size as usize)
            .map_err(|e| format!("page {page}: {e}"))?
    };
    if bytes.len() != info.size as usize || page_hash(&bytes) != info.hash {
        return Err(format!("page {page}: damaged (size or hash differs)"));
    }
    Ok(bytes)
}

/// The streamed pages of `vgeo`, and the index of the first one.
fn streamed(vgeo: &VirtualGeometry) -> (u32, Vec<StreamedPage>) {
    (vgeo.pages.len() as u32, vgeo.streamed.clone())
}

/// Pages from the page section in memory.
#[derive(Debug)]
pub struct SectionPages {
    section: Arc<[u8]>,
    first: u32,
    pages: Vec<StreamedPage>,
}

impl SectionPages {
    /// The streamed pages of a decoded mesh (`None` without a page section).
    pub fn new(vgeo: &VirtualGeometry) -> Option<SectionPages> {
        let section = Arc::clone(vgeo.section.as_ref()?);
        let (first, pages) = streamed(vgeo);
        Some(SectionPages {
            section,
            first,
            pages,
        })
    }

    /// The tiles of a decoded virtual texture (M5.1; `None` without a tile section). Tile `i`
    /// is read as stream `i`.
    pub fn for_texture(texture: &TextureAsset) -> Option<SectionPages> {
        let vt = texture.virtual_texture.as_ref()?;
        Some(SectionPages {
            section: Arc::clone(vt.section.as_ref()?),
            first: 0,
            pages: vt.tiles.clone(),
        })
    }
}

impl PageSource for SectionPages {
    fn read(&self, page: u32, done: PageDone) {
        let result = page
            .checked_sub(self.first)
            .and_then(|i| self.pages.get(i as usize))
            .ok_or_else(|| format!("page {page} is not streamed"))
            .and_then(|info| {
                let start = info.offset as usize;
                let stored = self
                    .section
                    .get(start..start + info.stored as usize)
                    .ok_or_else(|| format!("page {page}: outside the page section"))?;
                finish(page, info, stored.to_vec(), false)
            });
        done(result);
    }
}

/// Pages read in place from the cooked file through the I/O scheduler.
#[derive(Debug)]
pub struct FilePages {
    scheduler: Arc<IoScheduler>,
    file: Arc<IoFile>,
    /// File offset of the page section.
    section: u64,
    first: u32,
    pages: Vec<StreamedPage>,
    priority: IoPriority,
}

impl FilePages {
    /// The streamed pages of `vgeo`, whose cooked bytes lie at `place` (`None` without a page
    /// section, or when the file cannot be opened or is shorter than the section).
    pub fn open(
        scheduler: Arc<IoScheduler>,
        place: &InPlace,
        vgeo: &VirtualGeometry,
    ) -> Option<FilePages> {
        let (first, pages) = streamed(vgeo);
        FilePages::open_section(scheduler, place, vgeo.page_section, first, pages)
    }

    /// The tiles of a virtual texture whose cooked bytes lie at `place` (M5.1; `None` without
    /// a tile section, or when the file cannot be opened or is too short). Tile `i` is read as
    /// stream `i`.
    pub fn for_texture(
        scheduler: Arc<IoScheduler>,
        place: &InPlace,
        texture: &TextureAsset,
    ) -> Option<FilePages> {
        let vt = texture.virtual_texture.as_ref()?;
        FilePages::open_section(scheduler, place, vt.tile_section, 0, vt.tiles.clone())
    }

    /// Streams `first..` at `streams` in a section of `section_len` bytes at the end of the
    /// cooked bytes at `place`.
    fn open_section(
        scheduler: Arc<IoScheduler>,
        place: &InPlace,
        section_len: u64,
        first: u32,
        streams: Vec<StreamedPage>,
    ) -> Option<FilePages> {
        if section_len == 0 || section_len > place.len {
            return None;
        }
        let file = scheduler.open(&place.path).ok()?;
        Some(FilePages {
            scheduler,
            file,
            section: place.offset + place.len - section_len,
            first,
            pages: streams,
            priority: IoPriority::High,
        })
    }
}

impl PageSource for FilePages {
    fn read(&self, page: u32, done: PageDone) {
        let Some(info) = page
            .checked_sub(self.first)
            .and_then(|i| self.pages.get(i as usize))
            .copied()
        else {
            return done(Err(format!("page {page} is not streamed")));
        };
        let mut request = ReadRequest::new(
            Arc::clone(&self.file),
            self.section + info.offset,
            u64::from(info.stored),
            self.priority,
        );
        request.gdeflate_size = Some(u64::from(info.size));
        self.scheduler.read(request, move |result| {
            done(
                result
                    .map_err(|e| format!("page {page}: {e}"))
                    .and_then(|data| finish(page, &info, data.bytes, data.decompressed)),
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use fe_asset::vgeo::{Page, VirtualGeometry};

    use super::*;

    /// A virtual geometry record with three pages (the first a root page), split into a page
    /// section; the original pages.
    fn split() -> (VirtualGeometry, Vec<u8>, Vec<Vec<u8>>) {
        let originals: Vec<Vec<u8>> = (0..3u8)
            .map(|k| {
                (0..40_000u32)
                    .map(|i| (i * 7 + u32::from(k) * 13) as u8 ^ (i >> 9) as u8)
                    .collect()
            })
            .collect();
        let mut vgeo = VirtualGeometry {
            origin: [0.0; 3],
            step: 1.0,
            clusters: Vec::new(),
            groups: Vec::new(),
            bvh: Vec::new(),
            bvh_clusters: Vec::new(),
            pages: originals
                .iter()
                .map(|b| Page { bytes: b.clone() })
                .collect(),
            root_pages: 1,
            streamed: Vec::new(),
            page_section: 0,
            section: None,
            levels: 1,
            source_triangles: 0,
        };
        let section = vgeo
            .split_streamed(|b| crate::gdeflate::compress(b, 6))
            .expect("split");
        (vgeo, section, originals)
    }

    fn read(source: &dyn PageSource, page: u32) -> Result<Vec<u8>, String> {
        let (sender, receiver) = mpsc::channel();
        source.read(page, Box::new(move |r| sender.send(r).expect("send")));
        receiver.recv().expect("done runs once")
    }

    #[test]
    fn pages_read_from_memory_and_in_place() {
        let (mut vgeo, section, originals) = split();
        vgeo.section = Some(Arc::from(section.as_slice()));
        let memory = SectionPages::new(&vgeo).expect("section");
        // The cooked file: something before the page section, as a container chunk would be.
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("mesh.cmesh");
        let mut file = vec![0xEEu8; 1000];
        file.extend_from_slice(&section);
        std::fs::write(&path, &file).expect("write");
        let place = InPlace {
            path: path.clone(),
            offset: 100,
            len: file.len() as u64 - 100,
        };
        let scheduler = Arc::new(IoScheduler::with_threads(2, false));
        let disk = FilePages::open(Arc::clone(&scheduler), &place, &vgeo).expect("open");
        for page in 1..3u32 {
            assert_eq!(
                read(&memory, page).expect("memory"),
                originals[page as usize]
            );
            assert_eq!(read(&disk, page).expect("disk"), originals[page as usize]);
        }
        assert!(read(&disk, 0).is_err(), "root pages are not streamed");
        assert!(read(&disk, 3).is_err());
        // A damaged byte in a page's stream is caught.
        let at = 1000 + vgeo.streamed[1].offset as usize + 40;
        file[at] ^= 0x55;
        std::fs::write(&path, &file).expect("write");
        let disk = FilePages::open(scheduler, &place, &vgeo).expect("open");
        assert!(read(&disk, 2).is_err(), "damage is detected");
        assert_eq!(read(&disk, 1).expect("intact page"), originals[1]);
    }

    #[test]
    fn texture_tiles_read_from_memory_and_in_place() {
        use fe_asset::texture::{PixelFormat, VirtualTexture, encode_with_tiles, mip_extent};
        // A 256² BC4 virtual texture: 4 tiles of level 0, levels 1 to 8 in the tail.
        let format = PixelFormat::Bc4;
        let mut texture = TextureAsset {
            guid: fe_asset::Guid::from_u128(3),
            name: "v".into(),
            format,
            width: 256,
            height: 256,
            mips: (1..9)
                .map(|l| {
                    let (w, h) = mip_extent(256, 256, l);
                    vec![0; format.image_size(w, h)]
                })
                .collect(),
            virtual_texture: None,
            roughness: None,
        };
        let tiles: Vec<Vec<u8>> = (0..4u32)
            .map(|k| {
                (0..texture.tile_bytes() as u32)
                    .map(|i| (i * 3 + k * 29) as u8 ^ (i >> 7) as u8)
                    .collect()
            })
            .collect();
        let (streams, section) =
            fe_asset::stream::build_section(tiles.iter().map(Vec::as_slice), |b| {
                crate::gdeflate::compress(b, 6)
            })
            .expect("section");
        texture.virtual_texture = Some(VirtualTexture {
            tail_level: 1,
            tiles: streams,
            tile_section: section.len() as u64,
            section: None,
        });
        let bytes = encode_with_tiles(&texture, &section);
        let decoded = fe_asset::texture::decode(&bytes).expect("decode");
        let memory = SectionPages::for_texture(&decoded).expect("tile section");
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("t.ctex");
        std::fs::write(&path, &bytes).expect("write");
        let place = InPlace {
            path,
            offset: 0,
            len: bytes.len() as u64,
        };
        let scheduler = Arc::new(IoScheduler::with_threads(1, false));
        let disk = FilePages::for_texture(scheduler, &place, &decoded).expect("open");
        for (i, tile) in tiles.iter().enumerate() {
            assert_eq!(&read(&memory, i as u32).expect("memory"), tile);
            assert_eq!(&read(&disk, i as u32).expect("disk"), tile);
        }
        assert!(read(&disk, 4).is_err());
        let regular = TextureAsset {
            virtual_texture: None,
            roughness: None,
            ..decoded
        };
        assert!(SectionPages::for_texture(&regular).is_none());
    }
}
