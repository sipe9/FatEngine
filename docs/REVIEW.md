# FatEngine project review

Reviewed on 2026-11-29 against the working tree, including the uncommitted M2.3 shader pipeline. Before M2.4, fix the cooker's output directory handling and the GPU readback type contract. The first can destroy existing files. The second can produce undefined behavior through safe Rust.

## Implementation findings

### High — A first cook can erase unrelated files

When the cook database is missing or incompatible, the cooker recursively deletes the requested output directory before validating the input assets. A first cook into a temporary directory containing an unrelated file succeeded and deleted that file without `--force`. Incremental cleanup also deletes files outside the current output set. [Cooker implementation](../tools/cook/src/lib.rs)

Reject output paths that overlap source roots. Require an empty or previously cooker-owned output directory, and prune only files recorded as cooker outputs. Cover first cook, forced cook, and incremental cleanup with a test that places an unrelated file in the destination and verifies it survives.

### High — GPU readback assumes more than the field traits guarantee

Any downstream crate can implement the safe `GpuType` trait for a four-byte type with restricted valid values. A containing struct can pass the derive's size, offset, and alignment checks. The safe `from_bytes` function can then construct that struct from a bit pattern its field cannot represent. This finding follows from the public API and the unsafe conversion. [GPU type and conversion contracts](../engine/gpu_types/src/lib.rs) · [Derive implementation](../engine/gpu_types_derive/src/lib.rs)

Require every field to satisfy a plain-data contract covering initialized bytes, absence of padding, and validity of every bit pattern. Use an audited unsafe trait or an established `Pod` bound. Add a compile-fail test showing that a restricted-value field cannot opt into readback through safe code alone.

### Medium — Hot reload leaves stale shader metadata and deleted libraries

In a running editor, renaming a feature in both the descriptor and HLSL preserved the compiled bytecode. The editor kept reporting the old feature name because the reload comparison uses an entry digest that omits the feature list. Deleting the layout-probe descriptor also left its library registered because the reload loop visits only currently discovered names. [Reload loop](../engine/game/src/shaders.rs) · [Digest construction](../tools/cook/src/shader_source.rs)

Compare the complete cooked library when deciding whether to replace it. After successful discovery, remove names that disappeared. Preserve the last working library when a source still exists and compilation fails. Extend the running-editor smoke test to check the feature list after a rename and library membership after deletion.

### Medium — Shader smoke checks misread successful loads

The runtime emitted `name="Engine/Shaders/Fill"`. The parser kept the quotation marks, so both editor and packaged smoke checks reported missing libraries. Parse the quoted value and use a captured runtime line as the regression fixture. Check that the parsed name, entry count, and digest match the values used for run-mode parity. [Signature parser](../tools/py/src/fetools/runner.py) · [Smoke assertions](../tools/py/src/fetools/suites.py)

### Medium — Broker test discovery and cleanup are vulnerable to overlapping runs

Broker suites for the same project write the same discovery filename. During review, attachment failed for the expected PID. Windows then refused to delete the temporary log while the child still held it open, masking the attachment failure and aborting CI. The shared filename is a plausible cause of the attachment failure. The cleanup order directly explains the locked log. [Broker suite](../tools/py/src/fetools/suites.py)

Give each run a unique discovery filename and stop the child in a `finally` block inside the temporary directory's lifetime. Check two simultaneous sessions and a forced attachment failure. The latter should report the original error and release its temporary files.

## Project plan

1. **Resolve the compiler decision before M2.4.** D-005 proposes Slang, while the working tree uses DXC and stores signed DXIL in the cooked format. Record whether DXC is the Win64 bring-up choice or the longer-term default, the evidence for that choice, and when Vulkan and Metal requirements will be revisited. Mark M2.3 in progress. [Decision record](DECISIONS.md) · [Shader pipeline plan](features/shader-pipeline.md) · [Milestone status](STATUS.md)
2. **Make the M2.7 performance gate reproducible.** The plan calls for flat CPU cost as instance count grows. Define the hardware adapter, fixed camera path, instance counts, timing statistic, and allowed increase. Collect an initial measurement during M2.4 and retain per-pass GPU timings alongside the CPU result. The hosted workflow uses WARP, so identify where the hardware run will take place. [Milestone plan](STATUS.md) · [Testing plan](TESTING.md) · [Hosted workflow](../.github/workflows/ci.yml)

## Verification

During the review, local `fe ci` on Windows with `FE_GPU=warp` passed the Rust workspace tests in packaged and all-feature configurations, the SampleGame tests, and all 49 Python tests. The two shader smoke checks failed. Broker cleanup subsequently aborted the run, leaving the full CI result incomplete. Separate runs using temporary directories reproduced the cooker deletion and both shader reload cases. Hardware performance measurements remain outside this review.
