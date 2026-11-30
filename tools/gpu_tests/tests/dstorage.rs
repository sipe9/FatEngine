//! DirectStorage GPU decompression (runtime-io-and-packaging.md): a GDeflate stream written by
//! `fe_io::gdeflate` is read from a file and decompressed by DirectStorage straight into a D3D12
//! buffer, then compared with the source. Needs the DirectStorage runtime (`fe setup`);
//! reports a skip without it.

#![cfg(windows)]

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{assert_clean, device, read_back};
use direct_storage::runtime_loaded::DStorageGetFactory;
use direct_storage::{
    DSTORAGE_COMPRESSION_FORMAT_GDEFLATE, DSTORAGE_DESTINATION, DSTORAGE_DESTINATION_BUFFER,
    DSTORAGE_PRIORITY_NORMAL, DSTORAGE_QUEUE_DESC, DSTORAGE_REQUEST,
    DSTORAGE_REQUEST_DESTINATION_BUFFER, DSTORAGE_REQUEST_OPTIONS, DSTORAGE_REQUEST_SOURCE_FILE,
    DSTORAGE_SOURCE, DSTORAGE_SOURCE_FILE, IDStorageFactory, IDStorageFile, IDStorageQueue,
    IDStorageStatusArray,
};
use fe_io::dstorage::{DLL_VERSION, available};
use fe_io::gdeflate;
use fe_rhi::MemoryKind;
use windows::core::{HSTRING, PCSTR};

fn dll_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("FE_DSTORAGE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
                "../../target/thirdparty/directstorage-{DLL_VERSION}"
            ))
        });
    if available(Some(&dir)) {
        Some(dir)
    } else {
        eprintln!(
            "DirectStorage runtime not found in {}: skipped (run `fe setup`)",
            dir.display()
        );
        None
    }
}

#[test]
fn directstorage_decompresses_gdeflate_into_a_gpu_buffer() {
    if dll_dir().is_none() {
        return;
    }
    let device = device();
    // Texture-like data: compressible, several tiles.
    let source: Vec<u8> = (0..(6 * gdeflate::TILE_SIZE + 4321))
        .map(|i| ((i / 3) % 256) as u8 ^ ((i * 31) % 7) as u8)
        .collect();
    let stream = gdeflate::compress(&source, gdeflate::DEFAULT_LEVEL).expect("compress");
    let tmp = tempfile::tempdir().expect("dir");
    let path = tmp.path().join("chunk.gdeflate");
    std::fs::write(&path, &stream).expect("write");

    let buffer = device
        .create_buffer(source.len() as u64, MemoryKind::Gpu, "test.dstorage.dst")
        .expect("buffer");
    // SAFETY: the runtime is loaded (dll_dir checked it).
    let factory: IDStorageFactory = unsafe { DStorageGetFactory() }.expect("factory");
    let desc = DSTORAGE_QUEUE_DESC {
        SourceType: DSTORAGE_REQUEST_SOURCE_FILE,
        Capacity: 128,
        Priority: DSTORAGE_PRIORITY_NORMAL,
        Name: PCSTR::null(),
        Device: std::mem::ManuallyDrop::new(Some(device.raw().clone())),
    };
    // SAFETY: a valid description with the test device.
    let queue: IDStorageQueue = unsafe { factory.CreateQueue(&desc) }.expect("queue");
    // SAFETY: valid wide path.
    let file: IDStorageFile =
        unsafe { factory.OpenFile(&HSTRING::from(path.as_os_str())) }.expect("open");
    // SAFETY: plain creation call.
    let status: IDStorageStatusArray =
        unsafe { factory.CreateStatusArray(1, PCSTR::null()) }.expect("status");
    let mut options = DSTORAGE_REQUEST_OPTIONS::default();
    options.set_SourceType(DSTORAGE_REQUEST_SOURCE_FILE);
    options.set_DestinationType(DSTORAGE_REQUEST_DESTINATION_BUFFER);
    options.set_CompressionFormat(DSTORAGE_COMPRESSION_FORMAT_GDEFLATE);
    let request = DSTORAGE_REQUEST {
        Options: options,
        Source: DSTORAGE_SOURCE {
            File: std::mem::ManuallyDrop::new(DSTORAGE_SOURCE_FILE {
                // SAFETY: borrowed interface copy, never released through it; `file` outlives the
                // request.
                Source: unsafe { direct_storage::readonly_copy(&file) },
                Offset: 0,
                Size: stream.len() as u32,
            }),
        },
        Destination: DSTORAGE_DESTINATION {
            Buffer: std::mem::ManuallyDrop::new(DSTORAGE_DESTINATION_BUFFER {
                // SAFETY: borrowed interface copy; the buffer outlives the request.
                Resource: unsafe { direct_storage::readonly_copy(buffer.raw()) },
                Offset: 0,
                Size: source.len() as u32,
            }),
        },
        UncompressedSize: source.len() as u32,
        CancellationTag: 0,
        Name: PCSTR::null(),
    };
    // SAFETY: a valid request; everything it references lives until the status completes.
    unsafe {
        queue.EnqueueRequest(&request);
        queue.EnqueueStatus(&status, 0);
        queue.Submit();
    }
    let start = Instant::now();
    // SAFETY: slot 0 of a one-entry status array.
    while !unsafe { status.IsComplete(0) } {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "DirectStorage never completed"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // SAFETY: as above.
    unsafe { status.GetHResult(0) }.expect("GPU decompression succeeded");
    let back = read_back(&device, &buffer);
    assert_eq!(back.len(), source.len());
    assert!(
        back == source,
        "the GPU-decompressed bytes equal the source"
    );
    assert_clean(&device);
}
