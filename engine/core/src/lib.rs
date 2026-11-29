//! FatEngine core: the foundation layer used by every other crate.
//!
//! Contents so far: build information, logging, tick-based time, the job system, profiling
//! (Tracy) and statistics counters. See `docs/features/core.md` for the full scope.

pub mod build_info;
pub mod jobs;
pub mod log;
pub mod profile;
pub mod stats;
pub mod time;
