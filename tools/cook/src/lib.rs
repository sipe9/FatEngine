//! FatEngine cooker.
//!
//! This is a **tool crate**. Editor builds link it for cook-on-the-fly (editor-standalone mode);
//! packaged builds never do (enforced by `fe test firewall`). Cooking itself arrives in M3
//! (docs/features/asset-pipeline.md).

/// Cooker version, part of every derived-data cache key once processors exist.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether asset processing is implemented in this build (false until M3).
pub const PROCESSORS_AVAILABLE: bool = false;
