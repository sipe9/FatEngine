# Runtime I/O & Packaging

| | |
|---|---|
| **Status** | Not started |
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
1. Loose-file async loader (overlapped I/O) + handle system
2. Container writer (cook) + reader
3. I/O scheduler with priorities, deadlines and cancellation
4. DirectStorage backend + GDeflate GPU decompression + CPU fallback
5. Patching/mount priority
6. Stats + perf tests

## Open questions
- Is Oodle (licensed) worth evaluating for CPU-side data on consoles, where hardware decompressors define the best format? Decide per platform.
