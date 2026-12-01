//! FatEngine runtime asset types.
//!
//! This crate ships in packaged builds. It defines what the runtime *consumes*: cooked asset
//! formats and the content manifest. Intermediate (editor) formats and cooking live in the
//! `fe_cook` tool crate, which depends on this one, never the reverse.

pub mod asset_ref;
pub mod cooked;
pub mod font;
pub mod guid;
pub mod manifest;
pub mod map;
pub mod material;
pub mod mesh;
pub mod scene;
pub mod shader;
pub mod stream;
pub mod texture;
pub mod vgeo;

pub use asset_ref::AssetRef;
pub use guid::Guid;
