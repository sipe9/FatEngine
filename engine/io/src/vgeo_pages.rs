//! Streamed virtual geometry pages (virtual-geometry.md, M4.6): [`PageSource`]s for the pages
//! a cooked mesh keeps in its page section ([`fe_asset::vgeo::VirtualGeometry::streamed`]).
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
        if vgeo.page_section == 0 || vgeo.page_section > place.len {
            return None;
        }
        let file = scheduler.open(&place.path).ok()?;
        let (first, pages) = streamed(vgeo);
        Some(FilePages {
            scheduler,
            file,
            section: place.offset + place.len - vgeo.page_section,
            first,
            pages,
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
}
