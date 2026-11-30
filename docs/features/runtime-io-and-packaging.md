# Runtime I/O & Packaging

| | |
|---|---|
| **Status** | In progress: async asset handles on the job system and the loose cooked loader, with cook-on-the-fly behind the same interface (M3.5) |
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
  - handles for games (streaming after the first frame) and hot reload of cooked assets (M3.9).
  - Cook-on-the-fly builds a cook session per asset: correct, but most of the editor's 0.48 s. A persistent session with an incremental registry would cut it.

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
2. Container writer (cook) + reader
3. I/O scheduler with priorities, deadlines and cancellation
4. DirectStorage backend + GDeflate GPU decompression + CPU fallback
5. Patching/mount priority
6. Stats + perf tests

## Open questions
- Is Oodle (licensed) worth evaluating for CPU-side data on consoles, where hardware decompressors define the best format? Decide per platform.
