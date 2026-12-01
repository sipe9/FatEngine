//! FatEngine runtime asset loading ([runtime-io-and-packaging.md](../../../docs/features/runtime-io-and-packaging.md)).
//!
//! This crate ships in packaged builds. It loads *cooked* assets by GUID from an
//! [`AssetSource`] into reference-counted, asynchronously loading [`Handle`]s, with the work on
//! the engine job system.
//!
//! - [`PakSource`]: `.fpak` containers mounted by priority (packaged builds; [`pak`]).
//! - [`LooseSource`]: loose cooked files under a content manifest (development staging).
//! - Editor-standalone builds plug cook-on-the-fly in as another source (`fe_game`).
//! - [`IoScheduler`] ([`sched`]): every container read in priority and deadline order, with
//!   cancellation, on I/O threads or DirectStorage; GDeflate chunks ([`gdeflate`]) decompress
//!   there or on the CPU.
//! - [`vgeo_pages`]: streamed virtual geometry pages, read in place through the scheduler or
//!   from a page section in memory.

mod asset;
#[cfg(windows)]
pub mod dstorage;
pub mod gdeflate;
mod loader;
pub mod pak;
pub mod sched;
mod source;
pub mod vgeo_pages;

pub use asset::{Dependency, LoadableAsset};
pub use loader::{AssetLoader, Handle, IoError, LoadState, LoaderStats};
pub use pak::{PakFile, PakSource};
pub use sched::{IoPriority, IoScheduler, ReadRequest, Ticket};
pub use source::{AssetSource, Cooked, Finish, InPlace, LoadDone, LooseSource, PackagedContent};

#[cfg(test)]
mod tests;
