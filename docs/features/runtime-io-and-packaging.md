# Runtime I/O & Packaging

| | |
|---|---|
| **Status** | In progress: async asset handles on the job system and the loose cooked loader, with cook-on-the-fly behind the same interface (M3.5); the `.fpak` container with patch mount priority, which packaged builds load from (M3.6); the I/O scheduler, DirectStorage and GDeflate (M3.7) |
| **Milestone** | M3 |
| **Crates** | `fe_io` (runtime), package writer in `fe_cook` |
| **Depends on** | [Platform](platform.md), [Core](core.md) |
| **Used by** | [Virtual geometry](virtual-geometry.md), [Virtual texturing](virtual-texturing.md), [World streaming](world-streaming.md), asset loading |
| **Tests** | [TESTING.md → Runtime I/O](../TESTING.md#runtime-io--packaging) |

## Goals
- Provide a high-throughput, low-latency async I/O path for streaming that can sustain many thousands of small requests per second, such as VT tiles and geometry pages.
- **GPU decompression** where available (DirectStorage + GDeflate on Win64), so the CPU does little or no decompression work for GPU data.
- Use a container format designed for streaming: aligned, chunked and compressed per chunk, with the data laid out in load order.
- Support patching and DLC.

## Implemented (M3.5: runtime loading)
- **`fe_io`** (runtime crate, ships in packaged builds; depends on `fe_asset` and `fe_core` only, so the dependency firewall holds):
  - **`AssetSource`**: the cooked bytes and kind of the asset with a GUID, called concurrently from job threads.
  - **`LooseSource`**: the loose cooked loader. A cooked content directory's manifest maps GUIDs (and startup assets' names) to cooked files. Packaged builds read through it.
  - **Cook-on-the-fly** in editor-standalone is another `AssetSource`: `fe_game::Content` cooks the asset with `fe_cook::cook_asset_on_the_fly`, behind the `editor` feature, so packaged builds never link the cooker.
- **`AssetLoader` and `Handle<T>`:** `load::<T>(guid)` returns a reference-counted handle at once, and the read and decode run as a job on `fe_core::jobs` (background priority).
  - **Deduplicated:** while any handle is alive, loading the GUID again returns the same handle (a cache of weak references). When the last handle goes, the asset is freed and a later load reads it again, which is also how a failed load is retried.
  - **Dependencies from the cooked data:** scene → meshes → materials → textures (`LoadableAsset::dependencies`); maps declare their placed scenes. A handle becomes `Ready` only once its dependencies are, and dependents keep their dependencies alive.
  - **No job blocks on another:** completion is callback-driven (a counter per asset). Only `Handle::wait`/`wait_timeout` callers block, never workers.
  - **Failures:** a missing or undecodable dependency fails its dependents with the chain of GUIDs (`IoError::Dependency`); a GUID of the wrong kind is `WrongKind`; a panicking source or decoder fails the handle instead of hanging its waiters.
  - Stats: requests, cache hits, reads, bytes and failures; `io.loads` and `io.bytes_read` engine stats.
- **Engine:** the game owns a job system (one worker per core but the main thread's) and an asset loader over its `Content`.
  - Map load requests every placed scene at once and then waits, so everything they reference loads in parallel. The map's content is complete before its first frame, which replays and golden tests rely on.
  - SampleGame's `Meshes` map (18 assets, 89 MiB): packaged 110 → 49 ms, editor-standalone (cook-on-the-fly, DDC warm) 1.2 s → 0.48 s; output unchanged.
- **Not yet:**
  - the `.fpak` container (M3.6);
  - the I/O scheduler with priorities, deadlines and cancellation, and DirectStorage (M3.7). Reads use `std::fs` on job workers until then;
  - zero-copy cooked layouts (cooked data is still postcard-decoded);
  - handles for games (streaming after the first frame). Hot reload of cooked assets came with M3.9 (below).
  - Cook-on-the-fly builds a cook session per asset: correct, but most of the editor's 0.48 s. A persistent session with an incremental registry would cut it.

## Implemented (M3.9: hot reload of cooked assets)
- **Watching** (`fe_game::content::AssetWatch`, polled every 250 ms on the main loop):
  - **Editor builds** keep a cook registry of the project and engine content and refresh it (only files whose time stamp moved are read). Modified assets count, and so do re-added ones: a save that does not parse drops the asset, and the fixed save brings it back.
  - **Loose packaged content** compares the cooked files' time stamps: cooking again into the staged directory updates a running game (assets already in the manifest).
  - **Containers** are immutable while mounted: not watched.
- **Applying** (`fe_game::placement::Placement`, which now remembers what the map placed and who uses what):
  - the loader forgets changed GUIDs (`AssetLoader::evict`), so they are read again; handles already given out keep their asset;
  - a **material** is replaced in place (`Scene::set_material`): every mesh using it follows;
  - a **texture** is uploaded again and the materials using it are rebuilt;
  - a **mesh** is uploaded again and its instances move to it;
  - a **scene** has its instances removed and placed again from its new nodes;
  - a changed map is reported (restart to apply its settings).
- **Failures:** an asset that fails to load or cook keeps its previous version; the error is logged with the asset's GUID and listed in `engine_info.assets.last.failed`.
- **Automation:** `engine_info.assets` reports whether hot reload is on, the number of passes that changed something, and the last pass (meshes, materials, textures, scenes, failures). The log line is `assets reloaded`.
- **Cost:** a material edit on SampleGame's `Meshes` map applies in about 250 ms in editor builds, almost all of it cook-on-the-fly (a cook session per asset, and the material's textures are loaded again as its dependencies). The pass runs on the main thread, so it hitches one frame; editing sessions only.
- **Not yet:** replaced meshes and textures stay resident until the map unloads; assets new to a loose manifest and map settings need a restart; the pass is not asynchronous.

## Implemented (M3.6: the `.fpak` container)
- **Format** (`fe_io::pak`; one definition of the layout for writer and reader):
  - a 128-byte header: magic, version, **mount priority**, alignment, entry count, TOC offset, the TOC's BLAKE3, and a BLAKE3 of the header's first 64 bytes, so any damaged header field is detected;
  - chunks at 4 KiB alignment, each **zstd**-compressed or stored;
  - an aligned table of contents of fixed 96-byte entries sorted by GUID (binary search): kind, compression, offset, stored and uncompressed sizes, and the BLAKE3 of the uncompressed bytes.
  - The content manifest (names, kinds, startup map) is a chunk too (nil GUID).
- **Reader:** `PakFile` validates everything before use:
  - the header checksum, the TOC hash and bounds, sorted unique entries, known kinds and compressions, chunk bounds, and size limits against corrupt allocations;
  - every chunk read checks its size and hash.
  - Reads are positional (`seek_read`/`read_at`), so threads share one file handle without a cursor.
- **Mount priority:** `PakSource` mounts every `.fpak` of a directory, highest priority first. An asset comes from the highest-priority container that holds it, and the manifest is their union. Equal priorities are refused, because the order would be arbitrary.
- **Writer** (`fe_cook::pak`, `fe-cook pak --content <dir> --out <file> [--priority] [--level] [--base]`):
  - deterministic: manifest first, then assets in manifest order, each compressed on its own in parallel, the TOC sorted by GUID;
  - a chunk is stored if zstd saves under 3%;
  - written beside its destination and renamed into place;
  - **patches:** `--base` writes only the assets whose bytes differ from the base container (by its hashes) plus the full new manifest; mounted at a higher priority, the patch overrides the base without rewriting it.
- **Packaged builds load from it:** `fe package` stages `Content/<Project>.fpak` (`--loose` stages loose files for debugging). `fe_io::PackagedContent` opens a content directory as containers if it has any, loose files otherwise, and the game logs which (`content opened content="fpak"`).
- **SampleGame:**
  - 32 assets, 89.2 MiB of cooked data → a **31.7 MiB** container (level 9) in 0.34 s; 5 chunks stored. Level 19 gives 30.2 MiB in 4.2 s, so level 9 is the default.
  - Reading and verifying every chunk takes 93 ms serially, 41 ms in parallel; the critical path is one 21 MiB texture chunk (30 ms to decompress).
  - Placing the `Meshes` map takes 89 ms from the container against 54 ms from loose files (headless, same binary): the price of 2.8× smaller content, until GPU decompression and per-mip chunks (M3.7) take large textures off the CPU's critical path.
- **Not yet:**
  - GDeflate and DirectStorage (M3.7); signing (with release tooling);
  - chunk order by estimated load order (manifest order for now);
  - removing assets through a patch (the union keeps the base's entries);
  - a libFuzzer target for the reader (a corruption sweep covers it for now).

## Implemented (M3.7: I/O scheduler, DirectStorage, GDeflate)
- **`fe_io::sched::IoScheduler`:** one queue in front of a backend for every container read.
  - **Order:** priority (critical, high, normal, background), then earliest deadline, then arrival.
  - **Bounded queue depth:** a critical read that arrives behind a flood of background reads waits for one read, not for the flood.
  - **Deadlines:** late completions are counted; `drop_if_late` reads still queued at their deadline are never issued.
  - **Cancellation:** `Ticket::cancel` reports `NotStarted` (never issued), `Discarded` (result dropped) or `TooLate`; the callback runs exactly once.
  - **Stats:** submitted, completed, failed, cancelled, dropped late, deadline misses, bytes, peak in flight and completions per priority.
- **Backends:**
  - **`ThreadBackend`:** positional reads on dedicated I/O threads (8 by default), optionally unbuffered (sector-aligned offset, length and buffer).
  - **DirectStorage (Win64, `fe_io::dstorage`):**
    - one queue per priority (critical → realtime), memory destinations, so no D3D12 device is needed;
    - status-array slots and a set-event completion thread, with 64 reads in flight;
    - a 64 MiB staging buffer; larger reads go to a small thread fallback.
    - It decompresses GDeflate itself.
  - **`IoScheduler::best_available()`** picks DirectStorage when its runtime loads (`FE_DSTORAGE_DIR`, or next to the executable), otherwise threads, and logs which.
- **GDeflate (`fe_io::gdeflate`):**
  - **Framing:** DirectStorage's TileStream framing, written from Microsoft's source: an 8-byte header, a tile offset table whose entry 0 is the last tile's size, then 64 KiB tiles.
  - **Codec:** the reference libdeflate GDeflate code (`gdeflate-sys`).
  - **Decoding** validates the header, offsets and each tile's result. Streams of 32 or more tiles decode their tiles on several threads.
  - Tests check the framing in both directions against Microsoft's codec (`IDStorageCompressionCodec`).
- **Containers:**
  - `Compression::GDeflate` (code 2). The writer puts **textures and meshes in GDeflate by default** (`fe-cook pak --zstd` turns it off); everything else stays zstd.
  - Chunk hashes cover the decompressed bytes. GDeflate pages carry padding the decoder ignores, so a flip there leaves the data intact and is not an error; the corruption sweep accounts for that.
- **Loading:**
  - `AssetSource::load_async` returns a *finish* step (decompress and verify), which the loader runs on a job. `PakSource::use_scheduler` routes container reads through the scheduler, so I/O threads only read.
  - The loader takes an I/O priority (`load_with_priority`), and dependencies inherit it.
  - Packaged content opens with `best_available()`, and map placement (which the first frame waits for) loads at critical priority.
- **The DirectStorage runtime** (`dstorage.dll`, `dstoragecore.dll` 1.2.2) is fetched by `fe setup`/`fe test`/`fe ci` from NuGet at a pinned SHA-256 into `target/thirdparty/` (never committed) and staged next to packaged executables.
  - Without it everything falls back to threads.
  - **Distribution:** Microsoft's license allows shipping these two DLLs with an application, on conditions: end-user terms that protect Microsoft, and an indemnity. Decide this before shipping a game with them.
- **Benchmark (`fe-io-bench`, `perf/io/`; RTX 5060 Ti workstation, NVMe, a 1 GiB file of random bytes):**

  | Backend | 64 KiB random reads | 4 MiB reads | Critical p50 / p99 during a 256 KiB background flood | GDeflate decode (8 at once) |
  |---|---|---|---|---|
  | threads (OS cache) | 343 MiB/s | 3.2 GiB/s | 1.6 / 5.5 ms | 8.4 GiB/s (CPU) |
  | threads, unbuffered | 634 MiB/s | 5.2 GiB/s | 1.1 / 1.5 ms | 8.2 GiB/s (CPU) |
  | DirectStorage | **5.7 GiB/s** | 6.0 GiB/s | **0.27** / 2.4 ms | 6.6 GiB/s |

  - **DirectStorage** is ~9× faster for page-sized reads.
  - **Priorities work:** critical reads during the flood complete in about one read's time (the flood's drain would take seconds).
  - Buffered-thread numbers depend on what the OS cache holds (they varied 3× between runs). The unbuffered and DirectStorage rows measure the drive.
- **SampleGame `Meshes` map** (placement, packaged, median of 5 warm runs):

  | Container | Size | DirectStorage | I/O threads |
  |---|---|---|---|
  | zstd only | 31.7 MiB | 89 ms | 83 ms |
  | GDeflate textures + meshes | 34.7 MiB | 84 ms | **76 ms** |

  - Loading is decode-bound, not I/O-bound: zstd decompression and asset decoding dominate. GDeflate's parallel tile decoding takes the large texture chunk off the critical path (sequential decoding took 144 ms).
  - GPU destinations (decompressing straight into textures) pay off once cooked layouts are zero-copy.
- **Streamed virtual geometry pages (M4.6):** `AssetSource::in_place` says where an asset's cooked bytes lie uncompressed in a file (a loose file, or a stored container chunk). `fe_io::vgeo_pages::FilePages` reads single pages there through the scheduler (GDeflate, checked against a hash); `SectionPages` decompresses them from memory for meshes cooked on the fly. The container writer stores meshes with a page section uncompressed. The game shares one scheduler between container reads and pages.
- **Not yet:**
  - GPU-destination reads through the scheduler: a test does it directly, but the renderer's texture uploads still go through the CPU;
  - request batching across priorities;
  - an aging policy for starved background reads;
  - overlapped-I/O (IOCP) backend: the thread backend covers non-DirectStorage machines.

## Design

### Container format (`.fpak`)
- A header + table of contents (chunk ID → offset, sizes, compression, alignment) + chunk data.
- Chunk alignment fits DirectStorage and unbuffered I/O (4 KiB or larger).
- Compression per chunk:
  - **GDeflate**: GPU-bound data (geometry pages, VT tiles, textures). Decompressed on the GPU through DirectStorage, with a CPU fallback.
  - **zstd**: CPU-bound data (metadata, gameplay data).
- Chunk order follows the cook's estimated load order (cell order, then dependency order), which reduces seeks on HDDs.
- The container is signed and hashed. Each chunk carries an optional checksum, which development builds verify.
- A mount table with priority ordering lets patches override chunks without rewriting the base packages.

### I/O scheduler
- Requests have **priorities** (critical: blocking loads, high: visible VT/geometry pages, normal: streaming cells, background: prefetch) and **deadlines**.
- Requests can be cancelled. This matters for VT and geometry pages when the camera moves away before the data arrives.
- Backends: **DirectStorage** (Win64), overlapped I/O as the fallback, and platform-specific backends on consoles.
- Destinations: CPU memory, GPU upload heap, or directly into GPU buffers/textures (DirectStorage).
- Bandwidth and latency stats are exported to the profiler and perf tests.

### Asset loading
- Asset handles (`Handle<T>`) are reference-counted and load asynchronously. Dependencies are resolved from the cooked dependency table.
- Cooked data is designed for **zero-copy or near-zero-copy** loading: data is memory-mapped or read into place, pointers are fixed up through relative offsets, and no parsing is needed.
- The development-build loader reads "loose" cooked files, so iteration works without packaging.

## Work breakdown
1. ✅ Loose-file async loader + handle system (M3.5; reads on job workers, overlapped I/O with the scheduler in M3.7)
2. ✅ Container writer (cook) + reader (M3.6)
3. ✅ I/O scheduler with priorities, deadlines and cancellation (M3.7)
4. ✅ DirectStorage backend + GDeflate GPU decompression + CPU fallback (M3.7)
5. ✅ Patching/mount priority (M3.6; removals through patches later)
6. ✅ Stats + perf tests (M3.7: `IoStats`, `fe-io-bench`)

## Open questions
- Is Oodle (licensed) worth evaluating for CPU-side data on consoles, where hardware decompressors define the best format? Decide per platform.
