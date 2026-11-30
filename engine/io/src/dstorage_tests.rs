//! DirectStorage backend tests. They need the runtime DLLs (`fe setup` puts them in
//! `target/thirdparty/directstorage-<version>`, or `FE_DSTORAGE_DIR`); without them they report
//! a skip instead of failing.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use direct_storage::runtime_loaded::DStorageCreateCompressionCodec;
use direct_storage::{
    DSTORAGE_COMPRESSION_DEFAULT, DSTORAGE_COMPRESSION_FORMAT_GDEFLATE, IDStorageCompressionCodec,
};

use crate::dstorage::{DLL_VERSION, available};
use crate::gdeflate;
use crate::sched::{IoPriority, IoScheduler, ReadRequest};

fn dll_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("FE_DSTORAGE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
                "../../target/thirdparty/directstorage-{DLL_VERSION}"
            ))
        });
    if dir.join("dstorage.dll").is_file() && available(Some(&dir)) {
        Some(dir)
    } else {
        eprintln!(
            "DirectStorage runtime not found in {}: skipped (run `fe setup`)",
            dir.display()
        );
        None
    }
}

fn sample(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|i| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if i % 5 == 0 { x as u8 } else { (i % 61) as u8 }
        })
        .collect()
}

#[test]
fn directstorage_reads_ranges_and_decompresses_gdeflate() {
    let Some(dir) = dll_dir() else { return };
    let sched = IoScheduler::direct_storage(Some(&dir)).expect("DirectStorage scheduler");
    assert_eq!(sched.backend_name(), "directstorage");
    let raw = sample(2 * 1024 * 1024 + 333, 7);
    let packed_source = sample(5 * gdeflate::TILE_SIZE + 999, 11);
    let packed = gdeflate::compress(&packed_source, gdeflate::DEFAULT_LEVEL).expect("compress");
    let tmp = tempfile::tempdir().expect("dir");
    let path = tmp.path().join("ds.bin");
    let mut file_bytes = raw.clone();
    let packed_offset = file_bytes.len() as u64;
    file_bytes.extend_from_slice(&packed);
    std::fs::write(&path, &file_bytes).expect("write");
    let file = sched.open(&path).expect("open");

    let (sender, receiver) = mpsc::channel();
    let ranges: Vec<(u64, u64)> = (0..300u64)
        .map(|i| ((i * 7_919) % 2_000_000, 1 + (i * 4_099) % 50_000))
        .collect();
    for (k, (offset, len)) in ranges.iter().enumerate() {
        let sender = sender.clone();
        let request = ReadRequest::new(Arc::clone(&file), *offset, *len, IoPriority::ALL[k % 4]);
        sched.read(request, move |r| {
            let _ = sender.send((k, r));
        });
    }
    drop(sender);
    for (k, r) in receiver {
        let (offset, len) = ranges[k];
        let data = r.expect("read");
        assert!(!data.decompressed);
        assert_eq!(
            data.bytes,
            raw[offset as usize..(offset + len) as usize],
            "range {k}"
        );
    }
    // GDeflate: DirectStorage decompresses our stream.
    let mut request = ReadRequest::new(
        Arc::clone(&file),
        packed_offset,
        packed.len() as u64,
        IoPriority::High,
    );
    request.gdeflate_size = Some(packed_source.len() as u64);
    let data = sched.read_blocking(request).expect("gdeflate read");
    assert!(data.decompressed);
    assert_eq!(
        data.bytes, packed_source,
        "DirectStorage decodes fe_io GDeflate streams"
    );
    assert_eq!(sched.stats().completed, 301);
}

/// Reads larger than DirectStorage's staging buffer go through the fallback.
#[test]
fn reads_beyond_the_staging_buffer_still_work() {
    let Some(dir) = dll_dir() else { return };
    let sched = IoScheduler::direct_storage(Some(&dir)).expect("DirectStorage scheduler");
    let len = crate::dstorage::STAGING_BUFFER as usize + 3 * 4096 + 5;
    let bytes = sample(len, 3);
    let tmp = tempfile::tempdir().expect("dir");
    let path = tmp.path().join("big.bin");
    std::fs::write(&path, &bytes).expect("write");
    let file = sched.open(&path).expect("open");
    let data = sched
        .read_blocking(ReadRequest::new(file, 0, len as u64, IoPriority::Normal))
        .expect("oversize read");
    assert!(data.bytes == bytes);
}

/// The framing in both directions against Microsoft's codec: what fe_io writes DirectStorage
/// reads, and what DirectStorage writes fe_io reads.
#[test]
fn gdeflate_streams_match_the_directstorage_codec() {
    if dll_dir().is_none() {
        return;
    }
    // SAFETY: the runtime is loaded (checked above).
    let codec: IDStorageCompressionCodec =
        unsafe { DStorageCreateCompressionCodec(DSTORAGE_COMPRESSION_FORMAT_GDEFLATE, 0) }
            .expect("codec");
    for len in [1, 1000, gdeflate::TILE_SIZE, 3 * gdeflate::TILE_SIZE + 17] {
        let data = sample(len, len as u64);
        // fe_io → DirectStorage.
        let ours = gdeflate::compress(&data, gdeflate::DEFAULT_LEVEL).expect("compress");
        let mut out = vec![0u8; len];
        let mut written = 0usize;
        // SAFETY: valid buffers and sizes; `written` is a valid out pointer.
        unsafe {
            codec
                .DecompressBuffer(
                    ours.as_ptr().cast(),
                    ours.len(),
                    out.as_mut_ptr().cast(),
                    out.len(),
                    &mut written,
                )
                .expect("DirectStorage decompresses fe_io streams");
        }
        assert_eq!((written, &out), (len, &data), "{len} bytes");
        // DirectStorage → fe_io.
        // SAFETY: plain size query.
        let bound = unsafe { codec.CompressBufferBound(len) };
        let mut theirs = vec![0u8; bound];
        let mut size = 0usize;
        // SAFETY: valid buffers and sizes.
        unsafe {
            codec
                .CompressBuffer(
                    data.as_ptr().cast(),
                    len,
                    DSTORAGE_COMPRESSION_DEFAULT,
                    theirs.as_mut_ptr().cast(),
                    bound,
                    &mut size,
                )
                .expect("compress");
        }
        theirs.truncate(size);
        assert_eq!(
            gdeflate::decompress(&theirs, len).expect("fe_io decompresses DirectStorage streams"),
            data
        );
    }
}
