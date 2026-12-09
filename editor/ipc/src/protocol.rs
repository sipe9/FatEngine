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
//! - **Beside the model's state**, the snapshot holds what the host knows about files: the
//!   documents a crashed session left to recover, and open documents whose files changed on
//!   disk and wait for a decision. `recovery` and `disk` messages replace those lists whole.

use std::path::PathBuf;

use fe_asset::Guid;
use fe_editor_model::{CommandInfo, DiskChange, DocId, Event, Item, Node, Path};
use fe_reflect::Reflect;
use serde::{Deserialize, Serialize};

/// The protocol's version: a UI and a core must agree on it (`hello`).
pub const PROTOCOL_VERSION: u32 = 2;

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
    /// Recovers these files' autosaved changes from a session that did not close cleanly
    /// (`docs`: the documents, each opened with the changes as one undoable edit).
    Recover {
        files: Vec<PathBuf>,
    },
    /// Throws away what is left to recover (`done`).
    DiscardRecovery,
    /// Keeps the editor's version of a document whose file changed on disk (`done`): the
    /// notice goes, and saving writes over the file.
    KeepChanges {
        doc: DocId,
    },
    /// Closes the editor's window as its close button does (`done`): with unsaved changes the
    /// core asks the UI first (`confirm_close`).
    CloseWindow,
    /// Makes the editor's window fill its monitor without a frame (`on`), or puts it back as
    /// it was (`done`): F11's fullscreen viewport.
    SetFullscreen {
        on: bool,
    },
    /// Closes the editor (`done`), after saving every dirty document when `save`. Refused when
    /// saving fails: the editor stays open.
    Quit {
        save: bool,
    },
    /// Makes a folder under the content folder, with its parents (`done`). Names here are
    /// relative to the content folder, with `/` separators (`Maps/Caves`).
    CreateFolder {
        name: String,
    },
    /// Writes a new asset (`names`: its name): `root` with a fresh `guid` and a `name` from the
    /// file name, checked by its kind and saved.
    NewAsset {
        name: String,
        root: Node,
    },
    /// Renames a file or folder to the whole name `to` (`names`: it). Sidecars, and a `name`
    /// that follows the file name, go along; an open document follows its file. Refused for an
    /// importer's outputs and for open documents with unsaved changes.
    Rename {
        name: String,
        to: String,
    },
    /// Moves files and folders into `folder` (`""`: the top) (`names`: their new names, in
    /// order), as `rename` does.
    Move {
        names: Vec<String>,
        folder: String,
    },
    /// Copies a file beside itself with a fresh GUID and its own sidecars (`names`: the copy).
    Duplicate {
        name: String,
    },
    /// The files that reference any of these files (or the files in these folders) by GUID
    /// (`names`), the named files themselves left out.
    References {
        names: Vec<String>,
    },
    /// Deletes files (with their sidecars) and folders, to the recycle bin where the host has
    /// one (`done`). Open documents among them close; refused as `rename` is.
    Delete {
        names: Vec<String>,
    },
    /// Where the UI shows viewports (`done`): the whole list each time, so a viewport left out
    /// is gone. The host renders each one under the UI, in the hole the UI leaves for it.
    Viewports {
        /// Device pixels per CSS pixel.
        dpr: f64,
        viewports: Vec<ViewportRect>,
        /// What the page shows over viewports (popups, floating panels): input there is the
        /// page's.
        occluders: Vec<PageRect>,
    },
    /// Thumbnails of material document `doc`'s layer stack, as it stands (`done`): the host
    /// bakes them in the background and sends `material_previews` with the UI's `key`, so the
    /// UI can drop answers to older asks. A newer ask for a document replaces one not started.
    MaterialPreviews {
        doc: DocId,
        key: u32,
        /// The side in texels (at most [`MAX_PREVIEW_SIZE`]).
        size: u32,
    },
}

/// The largest thumbnail `material_previews` makes.
pub const MAX_PREVIEW_SIZE: u32 = 256;

/// A rectangle of the page in CSS pixels from its top left.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct PageRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// One viewport the UI shows: its place in CSS pixels from the page's top left, and what it
/// shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct ViewportRect {
    /// Chosen by the UI; the same id keeps the same viewport (its camera, its GPU state).
    pub id: String,
    /// The open map document it shows; `null` shows nothing.
    pub doc: Option<DocId>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// The renderer's debug view shown instead of the lit picture, by its `--vgeo-debug`
    /// name (`clusters`, `triangles`, `gi`, ...); empty or `off`: lit.
    #[serde(default)]
    pub debug_view: String,
    /// Render every frame, not only after a change (frame rates and GPU times mean
    /// something, a path tracer keeps adding samples).
    #[serde(default)]
    pub realtime: bool,
    /// Send its `viewport_stats` (a few times a second while they change).
    #[serde(default)]
    pub stats: bool,
    /// The transform gizmo's tool, axes and action centre. The viewport's keys change them in
    /// the core too (`viewport_gizmo`).
    #[serde(default)]
    pub gizmo: GizmoOptions,
    /// The 3D lines drawn over the picture.
    #[serde(default)]
    pub show: ViewportShow,
    /// Game view (G in the viewport): the picture as the game shows it, without the editor's
    /// lines, gizmo, and selection and hover outlines (`show` is kept for when it ends).
    #[serde(default)]
    pub game_view: bool,
}

/// The 3D lines a viewport draws over its picture (`fe_game::view_lines`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct ViewportShow {
    /// A grid on the ground plane (y = 0) around the camera, with the world's X and Z axes.
    #[serde(default = "yes")]
    pub grid: bool,
    /// A box around each selected placement, in its own axes.
    #[serde(default = "yes")]
    pub bounds: bool,
    /// The map's point and spot lights: where each is and how far it reaches.
    #[serde(default)]
    pub lights: bool,
}

fn yes() -> bool {
    true
}

impl Default for ViewportShow {
    fn default() -> ViewportShow {
        ViewportShow {
            grid: true,
            bounds: true,
            lights: false,
        }
    }
}

/// How a viewport's transform gizmo works (editor/app/src/gizmo.rs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct GizmoOptions {
    #[serde(default)]
    pub tool: GizmoTool,
    #[serde(default)]
    pub space: GizmoSpace,
    #[serde(default)]
    pub center: ActionCenter,
    #[serde(default)]
    pub snap: GizmoSnap,
}

/// The gizmo's snapping: each kind on or off, and its step. Ctrl while dragging turns it the
/// other way. Moves along World axes snap the primary placement's position to a grid of the
/// step; along other axes, the distance moved. Turns snap the angle turned; scale snaps the
/// primary placement's scale.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
pub struct GizmoSnap {
    #[serde(default)]
    pub move_on: bool,
    /// Metres.
    #[serde(default = "snap_move_step")]
    #[reflect(unit = "m")]
    pub move_step: f32,
    #[serde(default)]
    pub rotate_on: bool,
    #[serde(default = "snap_rotate_step")]
    #[reflect(unit = "degrees")]
    pub rotate_step: f32,
    #[serde(default)]
    pub scale_on: bool,
    #[serde(default = "snap_scale_step")]
    pub scale_step: f32,
}

fn snap_move_step() -> f32 {
    0.25
}

fn snap_rotate_step() -> f32 {
    15.0
}

fn snap_scale_step() -> f32 {
    0.1
}

impl Default for GizmoSnap {
    fn default() -> GizmoSnap {
        GizmoSnap {
            move_on: false,
            move_step: snap_move_step(),
            rotate_on: false,
            rotate_step: snap_rotate_step(),
            scale_on: false,
            scale_step: snap_scale_step(),
        }
    }
}

/// What dragging the selection in a viewport does (keys Q W E R).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum GizmoTool {
    /// No gizmo: clicks select.
    Select,
    #[default]
    Move,
    Rotate,
    /// Uniform (placements have one scale).
    Scale,
}

/// The gizmo's axes (key X toggles World and Local).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum GizmoSpace {
    #[default]
    World,
    /// The primary selected placement's own axes.
    Local,
    /// The view's: right, up, towards the viewer.
    Screen,
}

/// Where the gizmo stands and what rotation and scale turn about (as Modo's action centres).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum ActionCenter {
    /// The selection's bounds' centre.
    #[default]
    Selection,
    /// The primary placement's origin.
    Pivot,
    /// Each placement about its own origin (and with Local axes, along its own axes).
    Individual,
    /// The world's origin.
    Origin,
}

/// What a viewport shows and how fast, for its on-screen stats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, Reflect)]
pub struct ViewportStats {
    /// Frames rendered in the last second (0 when nothing changed: viewports render on
    /// demand unless `realtime`).
    pub fps: f64,
    /// The GPU's time for a frame, the median of recent frames (`null` before any).
    pub gpu_ms: Option<f64>,
    /// In physical pixels.
    pub width: u32,
    pub height: u32,
    pub instances: u64,
    pub meshes: u64,
    /// Triangles at full detail (virtual meshes: their source triangles).
    pub triangles: u64,
    /// Local lights.
    pub lights: u64,
    /// The selected placements' instances and triangles.
    pub selected_instances: u64,
    pub selected_triangles: u64,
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
    /// What is left to recover now (the whole list).
    Recovery {
        recoverable: Vec<RecoveryEntry>,
    },
    /// The open documents whose files changed on disk and wait for a decision now (the whole
    /// list).
    Disk {
        changes: Vec<DiskConflict>,
    },
    /// The viewports' renderer changed state.
    Renderer {
        renderer: RendererState,
    },
    /// Something to tell the user that no request asked for (a document reloaded because its
    /// file changed, autosave failing).
    Notice {
        text: String,
        error: bool,
    },
    /// Files were added, removed or renamed under the content folder: list them again.
    FilesChanged,
    /// A click in a viewport changed the selection in document `doc` (the selection itself
    /// came in events before this): Details shows it.
    Picked {
        doc: DocId,
    },
    /// The thumbnails `material_previews` asked for (`key` as asked), or why there are none
    /// (the stack's error, as a cook would report it).
    MaterialPreviews {
        doc: DocId,
        key: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previews: Option<StackPreviews>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// A viewport's stats, for viewports that asked (`stats`).
    ViewportStats {
        viewport: String,
        stats: ViewportStats,
    },
    /// A viewport's keys changed its gizmo (Q W E R, X): the UI shows and keeps the choice.
    ViewportGizmo {
        viewport: String,
        gizmo: GizmoOptions,
    },
    /// The window is closing with unsaved changes in these files: the UI asks whether to save
    /// them, then sends `quit`, or nothing to stay open.
    ConfirmClose {
        files: Vec<PathBuf>,
    },
}

impl ServerMessage {
    /// The message as the JSON text sent.
    pub fn to_text(&self) -> String {
        serde_json::to_string(self).expect("messages serialize")
    }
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
    /// sorted by name, and every folder in it (empty ones too), by name.
    Files {
        root: Option<PathBuf>,
        files: Vec<FileEntry>,
        #[serde(default)]
        folders: Vec<String>,
        /// The engine's content files (named `Engine/...`, as references resolve them), which
        /// asset pickers offer next to the project's; the content browser lists only `files`.
        #[serde(default)]
        engine: Vec<FileEntry>,
    },
    /// Files or folders, by name relative to the content folder.
    Names {
        names: Vec<String>,
    },
}

/// A material's layer stack as thumbnails: PNG data URLs (`data:image/png;base64,...`) of base
/// colour in sRGB.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
pub struct StackPreviews {
    /// The material's own values, under the layers.
    pub base: String,
    /// Bottom to top, as the document lists them.
    pub layers: Vec<LayerPreviews>,
}

/// One layer's thumbnails.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
pub struct LayerPreviews {
    /// The layer's source alone.
    pub source: String,
    /// Where it shows: its coverage, opacity included, as grey.
    pub mask: String,
    /// The stack up to and including this layer.
    pub after: String,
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
    /// The import that made it (`Imported/Helmet.fimport`): the importer owns it, so it is
    /// not renamed, moved or deleted here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<String>,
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
    /// Autosaved changes a session that did not close cleanly left to recover.
    pub recovery: Vec<RecoveryEntry>,
    /// Open documents whose files changed on disk, waiting for a decision.
    pub disk: Vec<DiskConflict>,
    /// The viewports' renderer.
    pub renderer: RendererState,
}

/// The renderer behind the viewports.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RendererState {
    /// Not started: no viewport has shown a map yet.
    #[default]
    Idle,
    /// Opening the GPU and compiling shaders.
    Starting,
    /// Rendering, on this GPU.
    Ready { adapter: String },
    /// It could not start (no GPU, missing engine content), or it was turned off
    /// (`--gpu none`).
    Unavailable { reason: String },
}

/// A document with autosaved changes to recover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Reflect)]
pub struct RecoveryEntry {
    pub file: PathBuf,
    /// The document had never been saved.
    pub new: bool,
    /// The file changed since the changes were made (a pull, another editor): recovering
    /// replaces that version.
    pub disk_changed: bool,
}

/// An open document whose file changed on disk: `modified` while it had unsaved changes (or
/// its new content would not load), or `deleted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
pub struct DiskConflict {
    pub doc: DocId,
    pub change: DiskChange,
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
