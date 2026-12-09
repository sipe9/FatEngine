//! FatEngine editor IPC (editor.md, work item 2): the messages between the editor core and
//! its web UI (D-007), as JSON text over whatever carries it (WebView2's `postMessage` in the
//! editor, a pipe in tests).
//!
//! - [`protocol`]: the messages. The UI sends requests; the core replies, and forwards the
//!   model's events, which with the snapshot `hello` returns are a complete log of its state.
//! - [`Session`]: serves one UI's requests from the [`fe_editor_model::EditorModel`].
//! - [`Mirror`]: the UI's copy of the state, rebuilt from those messages. The web UI keeps the
//!   same in TypeScript (`editor/ui/src/ipc`); this one is the reference it is tested against.
//! - [`typescript`]: the messages as TypeScript (`editor/schema/ipc.d.ts`), generated from
//!   their Rust types through `fe_reflect` (D-029).
//!
//! Editor crate: never linked by packaged builds (the dependency firewall forbids
//! `fe_editor*`).
//!
//! ```
//! use fe_editor_ipc::Session;
//! use fe_editor_model::EditorModel;
//!
//! let mut model = EditorModel::new();
//! let mut session = Session::new();
//! let out = session.handle_text(&mut model, r#"{"id": 1, "request": {"type": "hello", "protocol": 2}}"#);
//! assert!(out[0].starts_with(r#"{"type":"reply","id":1,"reply":{"kind":"welcome""#));
//! let out = session.handle_text(&mut model, r#"{"id": 2, "request": {"type": "undo"}}"#);
//! assert_eq!(out, [r#"{"type":"reply","id":2,"reply":{"kind":"label","label":null}}"#]);
//! ```

pub mod content;
mod mirror;
pub mod protocol;
mod session;
pub mod typescript;

pub use mirror::Mirror;
pub use protocol::{
    ActionCenter, ClientMessage, DiskConflict, DocumentState, ErrorCode, FileEntry, GizmoOptions,
    GizmoSnap, GizmoSpace, GizmoTool, IpcError, LayerPreviews, MAX_PREVIEW_SIZE, PROTOCOL_VERSION,
    PageRect, RecoveryEntry, RendererState, Reply, Request, ServerMessage, Snapshot, StackPreviews,
    ViewportRect, ViewportStats,
};
pub use session::{PreviewAsk, Session, ViewportLayout, WindowRequest, ipc_error, snapshot};
