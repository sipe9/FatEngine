//! GDeflate streams (runtime-io-and-packaging.md: GPU-bound chunks), in the exact framing
//! DirectStorage decompresses on the GPU, so the same bytes work through DirectStorage and
//! through this CPU fallback.
//!
//! ```text
//! header (8 bytes)  id = 4, magic = id ^ 0xFF, tile count (u16), then a u32 bit field:
//!                   tile size index (bits 0-1, always 1 = 64 KiB), last tile's size (2-19)
//! offsets           one u32 per tile: entry 0 holds the LAST tile's compressed size, entry
//!                   i > 0 the offset of tile i's data (tile 0 starts at 0)
//! data              the tiles, each an independent GDeflate page
//! ```
//!
//! (Microsoft DirectStorage, `GDeflate/GDeflate/TileStream.h` and `GDeflateCompress.cpp`,
//! Apache-2.0.) Pages are compressed and decompressed by the reference libdeflate GDeflate
//! code (`gdeflate-sys`). Decoding validates the header, the offsets and every page's result,
//! so damaged input is an error, never a panic or an out-of-bounds access.

use std::ffi::c_void;

use gdeflate_sys as sys;

/// Uncompressed bytes per tile.
pub const TILE_SIZE: usize = 64 * 1024;
/// Most tiles in one stream (the header's tile count is 16 bits).
pub const MAX_TILES: usize = (1 << 16) - 1;
/// The largest payload one stream holds.
pub const MAX_SIZE: usize = TILE_SIZE * MAX_TILES;
const CODEC_ID: u8 = 4;
const HEADER_SIZE: usize = 8;

/// Default compression level (1–12): close to the best ratio, still fast to write.
pub const DEFAULT_LEVEL: i32 = 9;

struct Compressor(*mut sys::libdeflate_gdeflate_compressor);

impl Drop for Compressor {
    fn drop(&mut self) {
        // SAFETY: allocated by `libdeflate_alloc_gdeflate_compressor`, freed once here.
        unsafe { sys::libdeflate_free_gdeflate_compressor(self.0) };
    }
}

struct Decompressor(*mut sys::libdeflate_gdeflate_decompressor);

impl Drop for Decompressor {
    fn drop(&mut self) {
        // SAFETY: allocated by `libdeflate_alloc_gdeflate_decompressor`, freed once here.
        unsafe { sys::libdeflate_free_gdeflate_decompressor(self.0) };
    }
}

/// Compresses `data` (1 byte to [`MAX_SIZE`]) into a stream.
pub fn compress(data: &[u8], level: i32) -> Result<Vec<u8>, String> {
    if data.is_empty() || data.len() > MAX_SIZE {
        return Err(format!(
            "GDeflate streams hold 1 to {MAX_SIZE} bytes, not {}",
            data.len()
        ));
    }
    // SAFETY: a plain allocation call; null is handled below.
    let compressor =
        Compressor(unsafe { sys::libdeflate_alloc_gdeflate_compressor(level.clamp(1, 12)) });
    if compressor.0.is_null() {
        return Err("cannot create a GDeflate compressor".into());
    }
    let mut pages = 0usize;
    // SAFETY: valid compressor; `pages` is a valid out pointer.
    let bound =
        unsafe { sys::libdeflate_gdeflate_compress_bound(compressor.0, TILE_SIZE, &mut pages) };
    if pages != 1 {
        return Err(format!("unexpected GDeflate page count {pages} per tile"));
    }
    let mut scratch = vec![0u8; bound];
    let tiles = data.len().div_ceil(TILE_SIZE);
    let mut packed: Vec<Vec<u8>> = Vec::with_capacity(tiles);
    for tile in data.chunks(TILE_SIZE) {
        let mut page = sys::libdeflate_gdeflate_out_page {
            data: scratch.as_mut_ptr().cast::<c_void>(),
            nbytes: scratch.len(),
        };
        // SAFETY: `tile` is valid for its length; `page` points into `scratch`, sized by the
        // library's bound for one tile; one output page as the bound reported.
        let written = unsafe {
            sys::libdeflate_gdeflate_compress(
                compressor.0,
                tile.as_ptr().cast(),
                tile.len(),
                &mut page,
                1,
            )
        };
        if written == 0 || page.nbytes > scratch.len() {
            return Err("GDeflate compression failed".into());
        }
        packed.push(scratch[..page.nbytes].to_vec());
    }
    let last = data.len() - (tiles - 1) * TILE_SIZE;
    let mut out =
        Vec::with_capacity(HEADER_SIZE + tiles * 4 + packed.iter().map(Vec::len).sum::<usize>());
    out.push(CODEC_ID);
    out.push(CODEC_ID ^ 0xFF);
    out.extend_from_slice(&(tiles as u16).to_le_bytes());
    // A full last tile is recorded as 0 (TileStream::SetUncompressedSize).
    let last_field = if last == TILE_SIZE { 0 } else { last as u32 };
    out.extend_from_slice(&(1u32 | (last_field << 2)).to_le_bytes());
    let mut offset = 0u32;
    for (i, tile) in packed.iter().enumerate() {
        let entry = if i == 0 {
            packed[tiles - 1].len() as u32
        } else {
            offset
        };
        out.extend_from_slice(&entry.to_le_bytes());
        offset += tile.len() as u32;
    }
    for tile in &packed {
        out.extend_from_slice(tile);
    }
    Ok(out)
}

/// The uncompressed size a stream declares (after validating its header).
pub fn uncompressed_size(stream: &[u8]) -> Result<usize, String> {
    let header = stream
        .get(..HEADER_SIZE)
        .ok_or("GDeflate stream shorter than its header")?;
    if header[0] != CODEC_ID || header[1] != CODEC_ID ^ 0xFF {
        return Err("not a GDeflate stream (bad id)".into());
    }
    let tiles = usize::from(u16::from_le_bytes([header[2], header[3]]));
    let bits = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if bits & 3 != 1 || bits >> 20 != 0 {
        return Err("unsupported GDeflate tile size or reserved bits".into());
    }
    let last = ((bits >> 2) & 0x3_FFFF) as usize;
    if tiles == 0 || last > TILE_SIZE {
        return Err("GDeflate stream with no tiles or a bad last tile size".into());
    }
    Ok(tiles * TILE_SIZE - if last == 0 { 0 } else { TILE_SIZE - last })
}

/// Streams with at least this many tiles decode on several threads.
const PARALLEL_TILES: usize = 32;

/// Decodes consecutive tiles into `out` (the tiles' uncompressed bytes, in order).
fn decode_tiles(pages: &[&[u8]], out: &mut [u8], first_tile: usize) -> Result<(), String> {
    // SAFETY: a plain allocation call; null is handled below.
    let decompressor = Decompressor(unsafe { sys::libdeflate_alloc_gdeflate_decompressor() });
    if decompressor.0.is_null() {
        return Err("cannot create a GDeflate decompressor".into());
    }
    for (k, page_bytes) in pages.iter().enumerate() {
        let out_start = k * TILE_SIZE;
        let out_len = (out.len() - out_start).min(TILE_SIZE);
        let mut page = sys::libdeflate_gdeflate_in_page {
            data: page_bytes.as_ptr().cast(),
            nbytes: page_bytes.len(),
        };
        let mut actual = 0usize;
        // SAFETY: the input page is a bounds-checked slice of the stream; the output range is
        // within `out` (`out_start + out_len <= out.len()`); `actual` is a valid out pointer.
        let result = unsafe {
            sys::libdeflate_gdeflate_decompress(
                decompressor.0,
                &mut page,
                1,
                out.as_mut_ptr().add(out_start).cast(),
                out_len,
                &mut actual,
            )
        };
        if result != sys::libdeflate_result_LIBDEFLATE_SUCCESS || actual != out_len {
            let i = first_tile + k;
            return Err(format!(
                "GDeflate tile {i} is corrupt (result {result}, {actual} of {out_len} bytes)"
            ));
        }
    }
    Ok(())
}

/// Decompresses a stream, which must hold exactly `expected` bytes.
pub fn decompress(stream: &[u8], expected: usize) -> Result<Vec<u8>, String> {
    let size = uncompressed_size(stream)?;
    if size != expected {
        return Err(format!(
            "GDeflate stream holds {size} bytes, expected {expected}"
        ));
    }
    let tiles = size.div_ceil(TILE_SIZE);
    let table_end = HEADER_SIZE + tiles * 4;
    let table = stream
        .get(HEADER_SIZE..table_end)
        .ok_or("GDeflate offset table truncated")?;
    let entry = |i: usize| {
        u32::from_le_bytes([
            table[i * 4],
            table[i * 4 + 1],
            table[i * 4 + 2],
            table[i * 4 + 3],
        ]) as usize
    };
    let data = &stream[table_end..];
    // Every tile's compressed range, validated up front.
    let mut pages: Vec<&[u8]> = Vec::with_capacity(tiles);
    for i in 0..tiles {
        let start = if i == 0 { 0 } else { entry(i) };
        let end = if i + 1 < tiles {
            entry(i + 1)
        } else {
            start + entry(0)
        };
        let page = data
            .get(start..end)
            .filter(|_| start <= end)
            .ok_or_else(|| format!("GDeflate tile {i} lies outside the stream"))?;
        pages.push(page);
    }
    let mut out = vec![0u8; size];
    // Tiles are independent: large streams decode on several threads (the CPU fallback's
    // critical path is one large texture chunk).
    let workers = if tiles >= PARALLEL_TILES {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .min(tiles / 8)
            .max(1)
    } else {
        1
    };
    let per_worker = tiles.div_ceil(workers);
    let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = out
            .chunks_mut(per_worker * TILE_SIZE)
            .zip(pages.chunks(per_worker))
            .enumerate()
            .map(|(w, (out_part, page_part))| {
                let first_tile = w * per_worker;
                let decode = move || decode_tiles(page_part, out_part, first_tile);
                if workers == 1 {
                    Err(decode)
                } else {
                    Ok(scope.spawn(decode))
                }
            })
            .collect();
        handles
            .into_iter()
            .map(|h| match h {
                Ok(handle) => handle
                    .join()
                    .unwrap_or_else(|_| Err("GDeflate decoder panicked".into())),
                Err(mut decode) => decode(),
            })
            .collect()
    });
    for r in results {
        r?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(len: usize) -> Vec<u8> {
        // Compressible but not trivial: a repeating pattern with noise.
        let mut state = 0x1234_5678u32;
        (0..len)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if i % 7 == 0 {
                    (state >> 24) as u8
                } else {
                    (i % 251) as u8
                }
            })
            .collect()
    }

    #[test]
    fn round_trips_across_tile_boundaries() {
        for len in [
            1,
            100,
            TILE_SIZE - 1,
            TILE_SIZE,
            TILE_SIZE + 1,
            3 * TILE_SIZE + 12_345,
            5 * TILE_SIZE,
            // These decode on several threads (≥ PARALLEL_TILES tiles).
            40 * TILE_SIZE + 123,
            64 * TILE_SIZE,
        ] {
            let data = sample(len);
            let stream = compress(&data, DEFAULT_LEVEL).expect("compress");
            assert_eq!(uncompressed_size(&stream), Ok(len));
            assert_eq!(
                decompress(&stream, len).expect("decompress"),
                data,
                "{len} bytes"
            );
            assert_eq!(stream[0], 4);
            assert_eq!(stream[1], 4 ^ 0xFF);
        }
        // Compressible data shrinks.
        let zeros = vec![0u8; 4 * TILE_SIZE];
        assert!(compress(&zeros, DEFAULT_LEVEL).expect("zeros").len() < 4096);
    }

    #[test]
    fn damaged_streams_are_errors() {
        // A damaged tile deep inside a large (parallel) stream never decodes to the original.
        let big = sample(48 * TILE_SIZE);
        let mut big_stream = compress(&big, DEFAULT_LEVEL).expect("compress");
        let mid = big_stream.len() - 1000;
        for b in &mut big_stream[mid..mid + 64] {
            *b = !*b;
        }
        assert_ne!(decompress(&big_stream, big.len()).ok(), Some(big));
        let data = sample(2 * TILE_SIZE + 77);
        let stream = compress(&data, DEFAULT_LEVEL).expect("compress");
        assert!(decompress(&stream, data.len() + 1).is_err(), "wrong size");
        assert!(
            decompress(&stream[..stream.len() - 9], data.len()).is_err(),
            "truncated"
        );
        let mut bad_id = stream.clone();
        bad_id[1] ^= 1;
        assert!(decompress(&bad_id, data.len()).is_err());
        let mut bad_offset = stream.clone();
        bad_offset[HEADER_SIZE + 4..HEADER_SIZE + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decompress(&bad_offset, data.len()).is_err());
        // Flipping bytes inside the data never panics (may decode garbage: the pak's hash
        // check catches that).
        for k in (HEADER_SIZE + 12..stream.len()).step_by(97) {
            let mut flipped = stream.clone();
            flipped[k] ^= 0x5A;
            let _ = decompress(&flipped, data.len());
        }
        assert!(compress(&[], DEFAULT_LEVEL).is_err());
    }
}
