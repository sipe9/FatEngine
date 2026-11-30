//! FatEngine runtime asset loading ([runtime-io-and-packaging.md](../../../docs/features/runtime-io-and-packaging.md)).
//!
//! This crate ships in packaged builds. It loads *cooked* assets by GUID from an
//! [`AssetSource`] into reference-counted, asynchronously loading [`Handle`]s, with the work on
//! the engine job system.
//!
//! - [`LooseSource`]: loose cooked files under a content manifest (packaged builds until the
//!   `.fpak` container, M3.6).
//! - Editor-standalone builds plug cook-on-the-fly in as another source (`fe_game`).
//! - The I/O scheduler (priorities, deadlines, cancellation, DirectStorage) arrives with M3.7;
//!   until then reads run on job workers.

mod asset;
mod loader;
mod source;

pub use asset::{Dependency, LoadableAsset};
pub use loader::{AssetLoader, Handle, IoError, LoadState, LoaderStats};
pub use source::{AssetSource, Cooked, LooseSource};

#[cfg(test)]
mod tests;
