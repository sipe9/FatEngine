//! Streamed sections (M4.6, generalized in M5.1): data a cooked asset keeps out of its resident
//! payload, as separately compressed GDeflate streams in a *section* at the end of the cooked
//! file, read on demand. Virtual geometry pages ([`crate::vgeo`]) and virtual texture tiles
//! ([`crate::texture`]) use it.
//!
//! The runtime reads a stream in place (a loose file or a stored container chunk, through the
//! I/O scheduler) or from the section bytes the decoder keeps (`fe_io::vgeo_pages`), and checks
//! it against its size and [`page_hash`] before use.

use serde::{Deserialize, Serialize};

/// Where a stream (a page, a tile) is in its section, and how to check it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamedPage {
    /// Byte offset of its GDeflate stream in the section.
    pub offset: u64,
    /// Stored (compressed) and uncompressed sizes in bytes.
    pub stored: u32,
    pub size: u32,
    /// [`page_hash`] of the uncompressed bytes.
    pub hash: u64,
}

/// The hash streams are checked with (FNV-1a, 64 bits): it catches damaged or stale reads, it
/// is not a security measure.
pub fn page_hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The completion of [`PageSource::read`]: the stream's bytes or what went wrong.
pub type PageDone = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>;

/// Provides streams on demand (the runtime streams them into GPU pools).
pub trait PageSource: Send + Sync + std::fmt::Debug {
    /// Starts reading stream `page` (an index into the asset's pages or tiles); `done` runs
    /// exactly once, on any thread, possibly before `read` returns.
    fn read(&self, page: u32, done: PageDone);
}

/// Compresses each item on its own with `compress` into one section; the streams' locations
/// and the section.
pub fn build_section<'a>(
    items: impl IntoIterator<Item = &'a [u8]>,
    compress: impl Fn(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<(Vec<StreamedPage>, Vec<u8>), String> {
    let mut streams = Vec::new();
    let mut section = Vec::new();
    for bytes in items {
        let stored = compress(bytes)?;
        streams.push(StreamedPage {
            offset: section.len() as u64,
            stored: stored.len() as u32,
            size: bytes.len() as u32,
            hash: page_hash(bytes),
        });
        section.extend_from_slice(&stored);
    }
    Ok((streams, section))
}

/// Checks that `streams` lie back to back from offset 0, fill a section of `section_len`
/// bytes, and that each holds `expected(i)` bytes (or at most `max_size` when it is `None`).
pub fn check_section(
    streams: &[StreamedPage],
    section_len: u64,
    max_size: usize,
    expected: impl Fn(usize) -> Option<usize>,
) -> Result<(), String> {
    let mut end = 0u64;
    for (i, s) in streams.iter().enumerate() {
        let size_ok = match expected(i) {
            Some(size) => s.size as usize == size,
            None => s.size as usize <= max_size,
        };
        if s.offset != end || !size_ok || s.stored == 0 {
            return Err(format!("stream {i}: bad location or size"));
        }
        end += u64::from(s.stored);
    }
    if end != section_len {
        return Err("the section does not match its streams".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_build_and_check() {
        let items: [&[u8]; 3] = [&[1; 10], &[2; 20], &[3; 5]];
        let (streams, section) =
            build_section(items, |b| Ok(b[..b.len() / 2 + 1].to_vec())).expect("build");
        assert_eq!(section.len(), 6 + 11 + 3);
        assert_eq!(streams[1].offset, 6);
        assert_eq!((streams[1].stored, streams[1].size), (11, 20));
        assert_eq!(streams[2].hash, page_hash(&[3; 5]));
        let sizes = [10, 20, 5];
        check_section(&streams, section.len() as u64, 0, |i| Some(sizes[i])).expect("valid");
        assert!(check_section(&streams, 19, 0, |i| Some(sizes[i])).is_err());
        assert!(check_section(&streams, 20, 0, |_| Some(10)).is_err());
        check_section(&streams, 20, 20, |_| None).expect("max size");
        assert!(check_section(&streams, 20, 19, |_| None).is_err());
        assert_ne!(page_hash(b"a"), page_hash(b"b"));
    }
}
