//! FatEngine editor model (editor.md, work item 2): the authoritative state of the editor
//! core. Documents are intermediate assets (canonical JSON, D-008) held as ordered trees;
//! every change is a transaction of invertible ops, which gives undo/redo, dirty tracking,
//! change events for the UI and scriptable commands from one mechanism.
//!
//! Editor crate: never linked by packaged builds (the dependency firewall forbids
//! `fe_editor*`). It knows no asset types itself: the editor registers a [`DocumentKind`] per
//! format, usually a [`TypedKind`] over the cooker's source type, so edits are checked by the
//! same validation the cooker applies.
//!
//! Besides edits the model keeps the selection ([`selection`]), notices files changed on disk
//! and reloads them as undoable edits, and autosaves dirty documents for crash recovery
//! ([`autosave`]).
//!
//! ```
//! use std::sync::Arc;
//! use fe_editor_model::{EditorModel, JsonKind, Node};
//!
//! let mut model = EditorModel::new();
//! model.register_kind(Arc::new(JsonKind::new("fthing", "fe.thing")));
//! let thing = Node::parse(
//!     r#"{"format": "fe.thing", "schema_version": 1,
//!         "guid": "d6eaf7e1-21bb-4cc1-b6b4-7c95d4fb8be5", "size": 1}"#,
//! )?;
//! let doc = model.create("Thing.fthing", thing)?;
//! model.transact("Grow", |tx| tx.set(doc, "/size", 2u32))?;
//! assert_eq!(model.get(doc, "/size")?.and_then(Node::as_u64), Some(2));
//! model.undo()?;
//! assert_eq!(model.get(doc, "/size")?.and_then(Node::as_u64), Some(1));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod autosave;
pub mod builtin;
mod diff;
mod error;
mod kind;
mod model;
mod node;
mod op;
mod path;
pub mod selection;

pub use autosave::{Recoverable, discard_autosave, recoverable};
pub use diff::diff;
pub use error::EditError;
pub use kind::{DocumentKind, JsonKind, TypedKind, Validate, check_header};
pub use model::{
    AsPath, CommandInfo, DEFAULT_HISTORY_LIMIT, DiskChange, DocId, EditorModel, Event, Handler,
    Transaction,
};
pub use node::{Node, NodeError, Object};
pub use op::{Op, OpError};
pub use path::{Path, PathError};
pub use selection::Item;

#[cfg(test)]
mod tests;
