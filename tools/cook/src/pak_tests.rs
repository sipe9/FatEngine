//! `.fpak` tests: the writer (`fe_cook::pak`) against the runtime reader (`fe_io::pak`).

use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_asset::manifest::{AssetKind, ContentManifest, FORMAT_VERSION, ManifestEntry};
use fe_io::pak::{ALIGNMENT, Compression, PakFile, PakSource};
use fe_io::{AssetSource, IoError};

use crate::pak::{PakOptions, write_pak};

/// A cooked content directory with assets 1..=n: even ones compressible text, odd ones
/// pseudo-random (incompressible) bytes, of varied sizes.
struct Content {
    dir: tempfile::TempDir,
    manifest: ContentManifest,
}

fn asset_bytes(n: u128, version: u8) -> Vec<u8> {
    let len = 100 + (n as usize * 7919) % 20_000;
    if n.is_multiple_of(2) {
        format!("asset {n} v{version} ")
            .repeat(len / 10)
            .into_bytes()
    } else {
        let mut x = (n as u64 ^ u64::from(version)).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }
}

impl Content {
    fn new(count: u128) -> Content {
        let dir = tempfile::tempdir().expect("dir");
        let mut c = Content {
            dir,
            manifest: ContentManifest {
                format_version: FORMAT_VERSION,
                project: "Game".into(),
                project_guid: Guid::from_u128(0xF),
                platform: "Win64".into(),
                config: "test".into(),
                startup_map: "Maps/A1".into(),
                assets: Vec::new(),
            },
        };
        for n in 1..=count {
            c.put(n, 0);
        }
        c
    }

    /// Writes asset `n` (`version` changes its bytes) and its manifest entry.
    fn put(&mut self, n: u128, version: u8) {
        let kind = if n == 1 {
            AssetKind::Map
        } else {
            AssetKind::Texture
        };
        let name = format!("Maps/A{n}");
        let file = format!("{name}.bin");
        let path = self.dir.path().join(&file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, asset_bytes(n, version)).unwrap();
        self.manifest
            .assets
            .retain(|a| a.guid != Guid::from_u128(n));
        self.manifest.assets.push(ManifestEntry {
            guid: Guid::from_u128(n),
            kind,
            name,
            file,
        });
        self.manifest.assets.sort_by(|a, b| a.name.cmp(&b.name));
        std::fs::write(
            self.dir.path().join(fe_asset::manifest::FILE_NAME),
            self.manifest.to_toml(),
        )
        .unwrap();
    }

    fn pak(&self, name: &str, options: &PakOptions) -> PathBuf {
        let out = self.dir.path().join("out").join(name);
        write_pak(self.dir.path(), &out, options).expect("write");
        out
    }
}

fn load(source: &dyn AssetSource, n: u128) -> Vec<u8> {
    source.load(Guid::from_u128(n)).expect("load").bytes
}

#[test]
fn every_asset_round_trips_aligned_compressed_where_it_pays() {
    let content = Content::new(40);
    let zstd_only = PakOptions {
        gpu_compression: false,
        ..PakOptions::default()
    };
    let path = content.pak("Game.fpak", &zstd_only);
    let pak = PakFile::open(&path).expect("open");
    assert_eq!(pak.manifest(), &content.manifest);
    assert_eq!(pak.entries().len(), 41, "40 assets and the manifest");
    for e in pak.entries() {
        assert!(e.offset.is_multiple_of(ALIGNMENT), "{e:?}");
        assert!(pak.header().toc_offset.is_multiple_of(ALIGNMENT));
        // Text compresses; random bytes are stored.
        let n = e.guid.as_u128_for_tests();
        if n != 0 {
            let expected = if n.is_multiple_of(2) {
                Compression::Zstd
            } else {
                Compression::Stored
            };
            assert_eq!(e.compression, expected, "asset {n}");
        }
    }
    let source = PakSource::mount(vec![pak]).expect("mount");
    for n in 1..=40 {
        assert_eq!(load(&source, n), asset_bytes(n, 0), "asset {n}");
    }
    let map = source
        .read_named(AssetKind::Map, "Maps/A1")
        .expect("by name");
    assert_eq!(map.bytes, asset_bytes(1, 0));
    assert!(matches!(
        source.load(Guid::from_u128(99)),
        Err(IoError::NotFound(_))
    ));
}

#[test]
fn writing_is_deterministic() {
    let content = Content::new(25);
    let a = content.pak("a.fpak", &PakOptions::default());
    let b = content.pak("b.fpak", &PakOptions::default());
    assert_eq!(std::fs::read(a).unwrap(), std::fs::read(b).unwrap());
}

#[test]
fn patches_hold_only_changes_and_override_their_base() {
    let mut content = Content::new(20);
    let base = content.pak("Game.fpak", &PakOptions::default());
    content.put(4, 1); // changed
    content.put(21, 0); // new
    content.manifest.startup_map = "Maps/A21".into();
    content.put(21, 0); // rewrites the manifest with the new startup map
    let patch = content.pak(
        "Game_patch1.fpak",
        &PakOptions {
            priority: 1,
            base: Some(base.clone()),
            ..PakOptions::default()
        },
    );
    let patch_file = PakFile::open(&patch).expect("patch");
    let mut in_patch: Vec<u128> = patch_file
        .entries()
        .iter()
        .map(|e| e.guid.as_u128_for_tests())
        .collect();
    in_patch.sort_unstable();
    assert_eq!(
        in_patch,
        [0, 4, 21],
        "the manifest, the changed and the new asset"
    );

    let source = PakSource::mount_dir(base.parent().unwrap()).expect("mount both");
    assert_eq!(source.paks()[0].header().priority, 1, "highest first");
    assert_eq!(load(&source, 4), asset_bytes(4, 1), "the patch wins");
    assert_eq!(
        load(&source, 5),
        asset_bytes(5, 0),
        "the base supplies the rest"
    );
    assert_eq!(load(&source, 21), asset_bytes(21, 0));
    assert_eq!(source.manifest().startup_map, "Maps/A21");
    assert_eq!(source.manifest().assets.len(), 21);
}

#[test]
fn equal_priorities_cannot_be_mounted_together() {
    let content = Content::new(3);
    content.pak("a.fpak", &PakOptions::default());
    let b = content.pak("b.fpak", &PakOptions::default());
    let err = PakSource::mount_dir(b.parent().unwrap()).expect_err("ambiguous order");
    assert!(err.to_string().contains("same mount priority"), "{err}");
}

/// Every way of damaging a container must surface as an error, never a panic or a wrong read.
fn damaged_reads(path: &Path, bytes: &[u8]) -> Result<usize, IoError> {
    std::fs::write(path, bytes).unwrap();
    let pak = PakFile::open(path)?;
    let mut ok = 0;
    for e in pak.entries().to_vec() {
        pak.read_entry(&e)?;
        ok += 1;
    }
    Ok(ok)
}

#[test]
fn corrupt_and_truncated_containers_are_errors_not_panics() {
    let content = Content::new(12);
    let path = content.pak("Game.fpak", &PakOptions::default());
    let good = std::fs::read(&path).unwrap();
    let pak = PakFile::open(&path).expect("open");
    let used: Vec<(u64, u64)> = pak
        .entries()
        .iter()
        .map(|e| (e.offset, e.offset + e.stored_size))
        .collect();
    // GDeflate pages carry alignment padding the decoder never reads: a flip there leaves
    // the chunk's data (verified by its hash) unchanged.
    let padded: Vec<(u64, u64)> = pak
        .entries()
        .iter()
        .filter(|e| e.compression == Compression::GDeflate)
        .map(|e| (e.offset, e.offset + e.stored_size))
        .collect();
    let toc = (pak.header().toc_offset, good.len() as u64);
    drop(pak);
    let scratch = content.dir.path().join("damaged.fpak");
    let mut detected = 0;
    // Flip one byte at a time across the whole file (every 13th byte).
    for at in (0..good.len()).step_by(13) {
        let mut bad = good.clone();
        bad[at] ^= 0x5A;
        let at = at as u64;
        // The header up to its checksum (bytes 96..128 are reserved), the TOC and the chunks
        // matter; alignment padding does not.
        let meaningful = at < 96
            || (toc.0..toc.1).contains(&at)
            || used.iter().any(|&(s, e)| (s..e).contains(&at));
        match damaged_reads(&scratch, &bad) {
            Err(_) => detected += 1,
            // Reads that succeed passed the hash check: the data is exactly right.
            Ok(_) => assert!(
                !meaningful || padded.iter().any(|&(s, e)| (s..e).contains(&at)),
                "a flip at {at} went unnoticed"
            ),
        }
    }
    assert!(detected > 100, "{detected} flips detected");
    // Truncations at many lengths.
    for len in (0..good.len()).step_by(997) {
        assert!(
            damaged_reads(&scratch, &good[..len]).is_err(),
            "truncated to {len}"
        );
    }
}

trait GuidForTests {
    fn as_u128_for_tests(&self) -> u128;
}

impl GuidForTests for Guid {
    fn as_u128_for_tests(&self) -> u128 {
        u128::from_be_bytes(*self.as_bytes())
    }
}

#[test]
fn gpu_compression_writes_gdeflate_chunks_for_gpu_bound_kinds() {
    let content = Content::new(12);
    let path = content.pak(
        "Game.fpak",
        &PakOptions {
            gpu_compression: true,
            ..PakOptions::default()
        },
    );
    let pak = PakFile::open(&path).expect("open");
    let source = PakSource::mount(vec![PakFile::open(&path).expect("open")]).expect("mount");
    for e in pak.entries() {
        let n = e.guid.as_u128_for_tests();
        let expected = match n {
            // The manifest is not GPU data: zstd.
            0 => Compression::Zstd,
            // Even assets (compressible textures) go GDeflate; odd ones are random: stored.
            n if n.is_multiple_of(2) => Compression::GDeflate,
            _ => Compression::Stored,
        };
        assert_eq!(e.compression, expected, "asset {n}");
        if n != 0 {
            assert_eq!(load(&source, n), asset_bytes(n, 0), "asset {n} reads back");
        }
    }
}

#[test]
fn scheduled_async_reads_match_synchronous_reads() {
    use std::sync::{Arc, mpsc};

    use fe_io::{IoPriority, IoScheduler};

    let content = Content::new(30);
    for gpu_compression in [false, true] {
        let path = content.pak(
            if gpu_compression {
                "Gpu.fpak"
            } else {
                "Cpu.fpak"
            },
            &PakOptions {
                gpu_compression,
                ..PakOptions::default()
            },
        );
        for unbuffered in [false, true] {
            let mut source =
                PakSource::mount(vec![PakFile::open(&path).expect("open")]).expect("mount");
            source
                .use_scheduler(Arc::new(IoScheduler::with_threads(3, unbuffered)))
                .expect("scheduler");
            let (sender, receiver) = mpsc::channel();
            for n in 1..=30u128 {
                let sender = sender.clone();
                let priority = IoPriority::ALL[n as usize % 4];
                source.load_async(
                    Guid::from_u128(n),
                    priority,
                    Box::new(move |finish| {
                        let _ = sender.send((n, finish()));
                    }),
                );
            }
            drop(sender);
            let mut count = 0;
            for (n, cooked) in receiver {
                assert_eq!(
                    cooked.expect("cooked").bytes,
                    asset_bytes(n, 0),
                    "asset {n}"
                );
                count += 1;
            }
            assert_eq!(count, 30);
            let stats = source.scheduler().expect("scheduler").stats();
            assert_eq!(stats.completed, 30);
            // Unknown GUIDs fail without touching the scheduler.
            let (sender, receiver) = mpsc::channel();
            source.load_async(
                Guid::from_u128(999),
                IoPriority::Normal,
                Box::new(move |finish| {
                    let _ = sender.send(finish());
                }),
            );
            assert!(matches!(
                receiver.recv().expect("result"),
                Err(IoError::NotFound(_))
            ));
        }
    }
}

/// A virtual texture with a tile section is stored uncompressed like a streamed mesh, and its
/// tiles read in place.
#[test]
fn virtual_textures_are_stored_and_read_in_place() {
    let mut content = Content::new(2);
    let (bytes, tiles) = crate::texture_cook::tests::streamed_texture();
    let file = "Textures/Big.ctex";
    let path = content.dir.path().join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    content.manifest.assets.push(ManifestEntry {
        guid: Guid::from_u128(78),
        kind: AssetKind::Texture,
        name: "Textures/Big".into(),
        file: file.into(),
    });
    std::fs::write(
        content.dir.path().join(fe_asset::manifest::FILE_NAME),
        content.manifest.to_toml(),
    )
    .unwrap();
    let pak_path = content.pak("Game.fpak", &PakOptions::default());
    let pak = PakFile::open(&pak_path).expect("open");
    let entry = pak.find(Guid::from_u128(78)).copied().expect("entry");
    assert_eq!(entry.compression, Compression::Stored);
    let source = PakSource::mount(vec![pak]).expect("mount");
    assert_eq!(load(&source, 78), bytes);
    let place = source.in_place(Guid::from_u128(78)).expect("in place");
    let texture = fe_asset::texture::decode(&bytes).expect("decode");
    let scheduler = std::sync::Arc::new(fe_io::IoScheduler::with_threads(2, false));
    let reader =
        fe_io::vgeo_pages::FilePages::for_texture(scheduler, &place, &texture).expect("tiles");
    for (i, original) in tiles.iter().enumerate() {
        let (sender, receiver) = std::sync::mpsc::channel();
        fe_asset::stream::PageSource::read(
            &reader,
            i as u32,
            Box::new(move |r| sender.send(r).expect("send")),
        );
        assert_eq!(
            &receiver.recv().expect("done").expect("tile"),
            original,
            "tile {i}"
        );
    }
}

/// A virtual mesh with a page section is stored uncompressed (its pages are compressed one by
/// one), so the runtime finds it in place and reads single pages through the I/O scheduler.
#[test]
fn streamed_meshes_are_stored_and_read_in_place() {
    let mut content = Content::new(3);
    let (bytes, pages) = crate::mesh_cook::tests::streamed_mesh();
    let file = "Meshes/Big.cmesh";
    let path = content.dir.path().join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    content.manifest.assets.push(ManifestEntry {
        guid: Guid::from_u128(77),
        kind: AssetKind::Mesh,
        name: "Meshes/Big".into(),
        file: file.into(),
    });
    std::fs::write(
        content.dir.path().join(fe_asset::manifest::FILE_NAME),
        content.manifest.to_toml(),
    )
    .unwrap();
    let pak_path = content.pak("Game.fpak", &PakOptions::default());
    let pak = PakFile::open(&pak_path).expect("open");
    let entry = pak.find(Guid::from_u128(77)).copied().expect("entry");
    assert_eq!(entry.compression, Compression::Stored);
    let source = PakSource::mount(vec![pak]).expect("mount");
    assert_eq!(load(&source, 77), bytes);
    // Compressed chunks have no place to read from; the stored mesh does.
    assert!(source.in_place(Guid::from_u128(2)).is_none());
    let place = source.in_place(Guid::from_u128(77)).expect("in place");
    assert_eq!(
        (place.offset, place.len),
        (entry.offset, bytes.len() as u64)
    );
    let mesh = fe_asset::mesh::decode(&bytes).expect("decode");
    let vgeo = mesh.virtual_geometry.as_ref().expect("vgeo");
    let scheduler = std::sync::Arc::new(fe_io::IoScheduler::with_threads(2, false));
    let reader = fe_io::vgeo_pages::FilePages::open(scheduler, &place, vgeo).expect("pages");
    for (page, original) in pages.iter().enumerate().skip(vgeo.root_pages as usize) {
        let (sender, receiver) = std::sync::mpsc::channel();
        fe_asset::vgeo::PageSource::read(
            &reader,
            page as u32,
            Box::new(move |r| sender.send(r).expect("send")),
        );
        assert_eq!(
            receiver.recv().expect("done").expect("page"),
            original.bytes,
            "page {page}"
        );
    }
}
