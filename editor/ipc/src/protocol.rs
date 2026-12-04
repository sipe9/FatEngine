//! The messages. Every message is one JSON object, sent as text (WebView2's `postMessage`,
//! or a line on a pipe).
//!
//! - **The UI sends** a [`ClientMessage`]: a request with an id it picks.
//! - **The core sends** [`ServerMessage`]s: the reply to each request (or an error), and the
//!   model's [`Event`]s. The events a request caused come before its reply, so when the UI
//!   sees a reply its mirror of the state already includes what the request did.
//! - **The first request is `hello`**, which checks the protocol version and answers with a
//!   [`Snapshot`]. From then on the snapshot plus the events rebuild the core's state
//!   ([`crate::Mirror`]). A UI that reloads says hello again and starts over.

use std::path::PathBuf;

use fe_asset::Guid;
use fe_editor_model::{CommandInfo, DocId, Event, Item, Node, Path};
use fe_reflect::Reflect;
use serde::{Deserialize, Serialize};

/// The protocol's version: a UI and a core must agree on it (`hello`).
pub const PROTOCOL_VERSION: u32 = 1;

/// A request from the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct ClientMessage {
    /// Chosen by the UI; the reply carries it back.
    pub id: u64,
    pub request: Request,
}

/// What the UI asks of the core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The first request: the UI's protocol version. Replied with `welcome` and a snapshot.
    Hello {
        protocol: u32,
    },
    /// The whole state again (`snapshot`).
    Snapshot,
    /// Runs a command as one transaction (`value`: its result). With `merge_key`, it merges
    /// into the previous entry of the same key (a slider or a drag) until `seal`.
    Execute {
        command: String,
        #[serde(default = "Node::object")]
        arguments: Node,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        merge_key: Option<String>,
    },
    /// Ends a merging edit (`done`).
    Seal,
    /// `label`: what was undone (`null` with nothing to undo).
    Undo,
    /// `label`: what was redone.
    Redo,
    /// Opens an intermediate asset, or finds it open (`doc`).
    Open {
        file: PathBuf,
    },
    /// Closes a document, unsaved changes and all (`done`).
    Close {
        doc: DocId,
    },
    Save {
        doc: DocId,
    },
    /// Saves every dirty document (`docs`: the ones saved).
    SaveAll,
    /// Reloads a document from its file as one undoable edit (`done`).
    Reload {
        doc: DocId,
    },
    /// The files under the project's content folder that `open` can open, with each asset's
    /// format and GUID (`files`): the file list, and the asset pickers' choices.
    Files,
}

/// A message from the core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// What changed, in order: the events of the request about to be replied to, or of work
    /// outside requests (a script, the file watcher).
    Events {
        events: Vec<Event>,
    },
    Reply {
        id: u64,
        reply: Reply,
    },
    /// A request failed and changed nothing (`id` is `null` when the message had none).
    Error {
        id: Option<u64>,
        error: IpcError,
    },
}

/// A request's result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reply {
    /// To `hello`.
    Welcome {
        protocol: u32,
        snapshot: Snapshot,
    },
    Snapshot {
        snapshot: Snapshot,
    },
    /// A command's result.
    Value {
        value: Node,
    },
    Done,
    /// The label undone or redone (`null`: nothing to do).
    Label {
        label: Option<String>,
    },
    Doc {
        doc: DocId,
    },
    Docs {
        docs: Vec<DocId>,
    },
    /// To `files`: the content folder (`null` when the session has none) and the files in it,
    /// sorted by name.
    Files {
        root: Option<PathBuf>,
        files: Vec<FileEntry>,
    },
}

/// A file `open` can open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
pub struct FileEntry {
    /// Relative to the content folder, with `/` separators (`Maps/Boot.fmap`).
    pub name: String,
    /// The path to open: the same text as a document's `file` once it is open.
    pub path: PathBuf,
    /// Its header's `format` (`fe.mesh`); `null` when the file has no readable header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Its header's `guid`, what references to it hold; `null` without a readable header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guid: Option<Guid>,
}

/// The core's state, as the UI mirrors it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
pub struct Snapshot {
    /// The open documents, by id.
    pub documents: Vec<DocumentState>,
    /// The selection; the last item is the primary one.
    pub selection: Vec<Item>,
    /// The label undo would undo.
    pub undo: Option<String>,
    /// The label redo would redo.
    pub redo: Option<String>,
    /// The commands `execute` runs, by name.
    pub commands: Vec<CommandInfo>,
}

/// An open document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
pub struct DocumentState {
    pub doc: DocId,
    pub file: PathBuf,
    /// It has changes not saved.
    pub dirty: bool,
    pub root: Node,
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
pub struct IpcError {
    pub code: ErrorCode,
    /// For people.
    pub message: String,
    /// The document it concerns, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<DocId>,
    /// The path in it, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Path>,
}

/// The kinds of failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The message is not a request.
    BadMessage,
    /// No `hello` yet, or a different protocol version.
    Protocol,
    /// An op did not fit the document.
    Op,
    /// Text that is not a JSON Pointer.
    Path,
    /// The edit would leave a document its kind rejects.
    Invalid,
    UnknownDocument,
    /// Nothing at a path that must name something.
    NotFound,
    /// No editor for the file's type.
    UnknownKind,
    Io,
    /// A file that is not JSON.
    Parse,
    UnknownCommand,
    BadArguments,
    /// A command's own failure.
    Failed,
    /// The undo history did not match the documents (a bug; the history was cleared).
    HistoryMismatch,
}
