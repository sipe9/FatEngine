//! FatEngine core: the foundation layer used by every other crate.
//!
//! Contents so far: build information, logging, tick-based time and the job system.
//! See `docs/features/core.md` for the full scope.

pub mod build_info;
pub mod jobs;
pub mod log;
pub mod time;
