//! A UI's session with the editor core: turns request text into reply texts against the
//! [`EditorModel`]. It knows no transport: the editor host passes it what the web view posts
//! and posts back what it returns.
//!
//! The session is the model's event consumer: it drains the model's events after each request
//! (and in [`Session::pump`], after work outside requests) and forwards them. Before `hello`
//! nothing is forwarded, since the snapshot `hello` answers with already holds it all; notices
//! wait and follow the welcome.
//!
//! It also holds what the host knows about files, which the snapshot carries beside the model:
//!
//! - **Recovery:** the documents a session that did not close cleanly autosaved
//!   ([`Session::set_recovery`]). The UI recovers them (`recover`) or throws them away
//!   (`discard_recovery`); once nothing is left, the folder is deleted.
//! - **Files changed on disk:** the host's file watcher names the documents whose files may
//!   have changed ([`Session::check_disk`]). A clean document reloads at once, as one
//!   undoable edit, with a notice. One with unsaved changes, one whose new content does not
//!   load, and one whose file was deleted wait for the UI's decision: `reload`, `close` or
//!   `keep_changes`.
//! - **Viewports:** where the UI shows them (`viewports`), for the host to render
//!   ([`Session::take_viewports`]).
//! - **Content files:** the content browser's operations ([`crate::content`]); deleting goes
//!   through the host's trash ([`Session::set_trash`]).

use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_editor_model::{DiskChange, DocId, EditError, EditorModel, Recoverable};

use crate::content::{self, Content, Trash};
use crate::protocol::{
    ClientMessage, DiskConflict, DocumentState, ErrorCode, FileEntry, GizmoOptions, IpcError,
    MAX_PREVIEW_SIZE, PROTOCOL_VERSION, PageRect, RecoveryEntry, RendererState, Reply, Request,
    ServerMessage, Snapshot, StackPreviews, ViewportRect, ViewportStats,
};

/// A `material_previews` ask, for the host to bake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewAsk {
    pub doc: DocId,
    pub key: u32,
    pub size: u32,
}

/// Where the UI shows its viewports (`viewports`): device pixels per CSS pixel, and each
/// viewport in CSS pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportLayout {
    pub dpr: f64,
    pub viewports: Vec<ViewportRect>,
    pub occluders: Vec<PageRect>,
}

/// What the UI asked of the editor's window, for the host to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowRequest {
    /// As the close button: ask about unsaved changes first.
    Close,
    /// Close now (what was unsaved was saved or discarded on purpose).
    Quit,
    /// Fill the monitor without a frame (`true`), or go back to the window as it was.
    Fullscreen(bool),
}

/// One UI's session.
#[derive(Debug, Default)]
pub struct Session {
    greeted: bool,
    /// The project's content folder, which `files` lists.
    content: Option<PathBuf>,
    /// The engine's content folder, which `files` lists apart (`Engine/` names).
    engine_content: Option<PathBuf>,
    /// The folder holding the autosave to recover, and what is left in it.
    recovery: Option<PathBuf>,
    recoverable: Vec<Recoverable>,
    /// Documents whose files changed on disk, waiting for a decision (by document id).
    disk: Vec<DiskConflict>,
    /// Notices from before `hello`, sent after the welcome.
    queued: Vec<ServerMessage>,
    /// The UI's latest viewport layout, until the host takes it.
    viewports: Option<ViewportLayout>,
    renderer: RendererState,
    /// What the UI asked of the window, until the host takes it.
    window: Option<WindowRequest>,
    /// Thumbnails asked for, until the host takes them (the latest per document).
    previews: Vec<PreviewAsk>,
    /// Where `delete` sends files (`None`: deleted for good).
    trash: Option<Trash>,
}

impl Session {
    pub fn new() -> Session {
        Session::default()
    }

    /// A session whose `files` request lists this folder.
    pub fn with_content(dir: impl AsRef<Path>) -> Session {
        let dir = dir.as_ref();
        Session {
            content: Some(std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf())),
            ..Session::default()
        }
    }

    /// Lists the engine's content folder too (`files`' `engine`, as `Engine/...`), for asset
    /// pickers: maps and materials reference the engine's assets like the project's.
    pub fn set_engine_content(&mut self, dir: impl AsRef<Path>) {
        let dir = dir.as_ref();
        self.engine_content = Some(std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf()));
    }

    /// Sends what `delete` deletes through `trash` (the recycle bin) instead of deleting it
    /// for good.
    pub fn set_trash(&mut self, trash: impl FnMut(&[PathBuf]) -> std::io::Result<()> + 'static) {
        self.trash = Some(Trash(Box::new(trash)));
    }

    /// Offers the documents an autosave folder holds for recovery (see
    /// [`fe_editor_model::recoverable`]); returns the `recovery` message for a UI already
    /// connected.
    pub fn set_recovery(
        &mut self,
        dir: impl AsRef<Path>,
        recoverable: Vec<Recoverable>,
    ) -> Vec<ServerMessage> {
        self.recovery = Some(dir.as_ref().to_path_buf());
        self.recoverable = recoverable;
        self.if_greeted(self.recovery_message())
    }

    /// The documents left to recover.
    pub fn recoverable(&self) -> &[Recoverable] {
        &self.recoverable
    }

    /// The documents whose files changed on disk and wait for a decision.
    pub fn disk_conflicts(&self) -> &[DiskConflict] {
        &self.disk
    }

    /// The host's file watcher saw these documents' files change (or may have): reloads the
    /// clean ones that did, and lists the rest for the UI. Returns the messages to send: the
    /// reloads' events, the new `disk` list, and notices.
    pub fn check_disk(&mut self, model: &mut EditorModel, docs: &[DocId]) -> Vec<ServerMessage> {
        let before = self.disk.clone();
        let mut notices = Vec::new();
        for &doc in docs {
            let Ok(file) = model.file(doc).map(display_name) else {
                continue;
            };
            let change = match model.disk_change(doc) {
                Ok(change) => change,
                Err(e) => {
                    notices.push(notice(format!("Could not check {file} on disk: {e}"), true));
                    continue;
                }
            };
            self.disk.retain(|c| c.doc != doc);
            match change {
                None => {}
                Some(DiskChange::Modified) if !model.is_dirty(doc).unwrap_or(true) => {
                    match model.reload(doc) {
                        Ok(()) => notices.push(notice(
                            format!("Reloaded {file}: it changed on disk"),
                            false,
                        )),
                        Err(e) => {
                            notices.push(notice(
                                format!("{file} changed on disk but does not load: {e}"),
                                true,
                            ));
                            self.disk.push(DiskConflict {
                                doc,
                                change: DiskChange::Modified,
                            });
                        }
                    }
                }
                Some(change) => self.disk.push(DiskConflict { doc, change }),
            }
        }
        self.disk.sort_by_key(|c| c.doc);
        let mut out = self.pump(model);
        if self.disk != before {
            out.extend(self.if_greeted(self.disk_message()));
        }
        for n in notices {
            out.extend(self.say(n));
        }
        out
    }

    /// A notice for the user: sent now, or after the welcome when no UI is connected yet.
    pub fn notify(&mut self, text: impl Into<String>, error: bool) -> Vec<ServerMessage> {
        self.say(notice(text.into(), error))
    }

    /// Tells a connected UI to list the content files again.
    pub fn files_changed(&self) -> Vec<ServerMessage> {
        self.if_greeted(ServerMessage::FilesChanged)
    }

    /// Tells a connected UI that a viewport click changed the selection in `doc`.
    pub fn picked(&self, doc: DocId) -> Vec<ServerMessage> {
        self.if_greeted(ServerMessage::Picked { doc })
    }

    /// Tells a connected UI viewport `viewport`'s stats.
    pub fn viewport_stats(&self, viewport: &str, stats: ViewportStats) -> Vec<ServerMessage> {
        self.if_greeted(ServerMessage::ViewportStats {
            viewport: viewport.to_owned(),
            stats,
        })
    }

    /// Tells a connected UI that viewport `viewport`'s keys changed its gizmo.
    pub fn viewport_gizmo(&self, viewport: &str, gizmo: GizmoOptions) -> Vec<ServerMessage> {
        self.if_greeted(ServerMessage::ViewportGizmo {
            viewport: viewport.to_owned(),
            gizmo,
        })
    }

    /// The model's state and the session's, as the UI mirrors them.
    pub fn snapshot(&self, model: &EditorModel) -> Snapshot {
        Snapshot {
            recovery: self.recovery_entries(),
            disk: self.disk.clone(),
            renderer: self.renderer.clone(),
            ..snapshot(model)
        }
    }

    fn say(&mut self, message: ServerMessage) -> Vec<ServerMessage> {
        if self.greeted {
            vec![message]
        } else {
            self.queued.push(message);
            Vec::new()
        }
    }

    fn if_greeted(&self, message: ServerMessage) -> Vec<ServerMessage> {
        if self.greeted {
            vec![message]
        } else {
            Vec::new()
        }
    }

    fn recovery_entries(&self) -> Vec<RecoveryEntry> {
        self.recoverable
            .iter()
            .map(|r| RecoveryEntry {
                file: r.file.clone(),
                new: r.new,
                disk_changed: r.disk_changed,
            })
            .collect()
    }

    fn recovery_message(&self) -> ServerMessage {
        ServerMessage::Recovery {
            recoverable: self.recovery_entries(),
        }
    }

    fn disk_message(&self) -> ServerMessage {
        ServerMessage::Disk {
            changes: self.disk.clone(),
        }
    }

    /// Recovers these files' autosaved changes, in order; the rest stay offered. With nothing
    /// left, the folder goes.
    fn recover(&mut self, model: &mut EditorModel, files: &[PathBuf]) -> Result<Reply, IpcError> {
        let picks: Vec<Recoverable> = files
            .iter()
            .map(|f| {
                self.recoverable
                    .iter()
                    .find(|r| same_file(&r.file, f))
                    .cloned()
                    .ok_or_else(|| {
                        bad_arguments("recover", format!("nothing to recover for {}", f.display()))
                    })
            })
            .collect::<Result<_, _>>()?;
        let mut docs = Vec::new();
        for r in picks {
            docs.push(model.recover(&r).map_err(|e| ipc_error(&e))?);
            self.recoverable.retain(|x| !same_file(&x.file, &r.file));
        }
        if self.recoverable.is_empty() {
            self.discard_recovery().map_err(|e| ipc_error(&e))?;
        }
        Ok(Reply::Docs { docs })
    }

    fn discard_recovery(&mut self) -> Result<(), EditError> {
        self.recoverable.clear();
        if let Some(dir) = self.recovery.take() {
            fe_editor_model::discard_autosave(&dir)?;
            // Gone, unless something else was put there.
            let _ = std::fs::remove_dir(&dir);
        }
        Ok(())
    }

    /// The renderer's new state; returns the `renderer` message for a UI already connected.
    pub fn set_renderer(&mut self, renderer: RendererState) -> Vec<ServerMessage> {
        if self.renderer == renderer {
            return Vec::new();
        }
        self.renderer = renderer;
        self.if_greeted(ServerMessage::Renderer {
            renderer: self.renderer.clone(),
        })
    }

    /// The viewport layout the UI sent since the last call, if it sent one.
    pub fn take_viewports(&mut self) -> Option<ViewportLayout> {
        self.viewports.take()
    }

    /// The `material_previews` asks since the last call, the latest per document.
    pub fn take_previews(&mut self) -> Vec<PreviewAsk> {
        std::mem::take(&mut self.previews)
    }

    /// Tells a connected UI the thumbnails of `ask`, or why there are none.
    pub fn material_previews(
        &self,
        ask: PreviewAsk,
        result: Result<StackPreviews, String>,
    ) -> Vec<ServerMessage> {
        let (previews, error) = match result {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(e)),
        };
        self.if_greeted(ServerMessage::MaterialPreviews {
            doc: ask.doc,
            key: ask.key,
            previews,
            error,
        })
    }

    /// What the UI asked of the window since the last call (`close_window`, `quit`,
    /// `set_fullscreen`).
    pub fn take_window(&mut self) -> Option<WindowRequest> {
        self.window.take()
    }

    /// Asks a connected UI whether to save these files before the window closes.
    pub fn confirm_close(&self, files: Vec<PathBuf>) -> Vec<ServerMessage> {
        self.if_greeted(ServerMessage::ConfirmClose { files })
    }

    /// The UI has said hello with a matching protocol.
    pub fn greeted(&self) -> bool {
        self.greeted
    }

    /// Handles one message's text; returns the messages to send back, in order. Text that is
    /// not a request gets an error (with its `id` when it has one).
    pub fn handle_text(&mut self, model: &mut EditorModel, text: &str) -> Vec<String> {
        let out = match serde_json::from_str::<ClientMessage>(text) {
            Ok(message) => self.handle(model, message),
            Err(e) => {
                let id = serde_json::from_str::<serde_json::Value>(text)
                    .ok()
                    .and_then(|v| v.get("id").and_then(serde_json::Value::as_u64));
                let error = IpcError {
                    code: ErrorCode::BadMessage,
                    message: format!("not a request: {e}"),
                    doc: None,
                    path: None,
                };
                vec![ServerMessage::Error { id, error }]
            }
        };
        out.iter().map(to_text).collect()
    }

    /// Handles a request: the events it caused, then its reply or error.
    pub fn handle(
        &mut self,
        model: &mut EditorModel,
        message: ClientMessage,
    ) -> Vec<ServerMessage> {
        let ClientMessage { id, request } = message;
        let (recovery, disk) = (self.recoverable.len(), self.disk.clone());
        let welcome =
            matches!(request, Request::Hello { protocol } if protocol == PROTOCOL_VERSION);
        let result = match request {
            Request::Hello { protocol } if protocol == PROTOCOL_VERSION => {
                // The snapshot holds every change so far: start the event stream after it.
                model.drain_events();
                self.greeted = true;
                Ok(Reply::Welcome {
                    protocol,
                    snapshot: self.snapshot(model),
                })
            }
            Request::Hello { protocol } => {
                self.greeted = false;
                Err(protocol_error(format!(
                    "the UI speaks protocol {protocol}, the core {PROTOCOL_VERSION}"
                )))
            }
            _ if !self.greeted => Err(protocol_error("the first request must be hello".into())),
            Request::Files => files(
                model,
                self.content.as_deref(),
                self.engine_content.as_deref(),
            )
            .map_err(|e| ipc_error(&e)),
            Request::CreateFolder { .. }
            | Request::NewAsset { .. }
            | Request::Rename { .. }
            | Request::Move { .. }
            | Request::Duplicate { .. }
            | Request::References { .. }
            | Request::Delete { .. } => self.content_request(model, request),
            Request::Snapshot => Ok(Reply::Snapshot {
                snapshot: self.snapshot(model),
            }),
            Request::Recover { files } => self.recover(model, &files),
            Request::DiscardRecovery => self
                .discard_recovery()
                .map(|()| Reply::Done)
                .map_err(|e| ipc_error(&e)),
            Request::Viewports {
                dpr,
                viewports,
                occluders,
            } => {
                self.viewports = Some(ViewportLayout {
                    dpr,
                    viewports,
                    occluders,
                });
                Ok(Reply::Done)
            }
            Request::MaterialPreviews { doc, key, size } => {
                self.ask_previews(model, doc, key, size)
            }
            Request::CloseWindow => {
                self.window = Some(WindowRequest::Close);
                Ok(Reply::Done)
            }
            Request::SetFullscreen { on } => {
                self.window = Some(WindowRequest::Fullscreen(on));
                Ok(Reply::Done)
            }
            Request::Quit { save } => if save {
                model.save_all().map(|_| ()).map_err(|e| ipc_error(&e))
            } else {
                Ok(())
            }
            .map(|()| {
                self.window = Some(WindowRequest::Quit);
                Reply::Done
            }),
            Request::KeepChanges { doc } => model
                .file(doc)
                .map(|_| {
                    self.disk.retain(|c| c.doc != doc);
                    Reply::Done
                })
                .map_err(|e| ipc_error(&e)),
            Request::Reload { doc } => run(model, Request::Reload { doc })
                .inspect(|_| self.disk.retain(|c| c.doc != doc))
                .map_err(|e| ipc_error(&e)),
            request => run(model, request).map_err(|e| ipc_error(&e)),
        };
        // Closed documents need no decision.
        let open = model.documents();
        self.disk.retain(|c| open.contains(&c.doc));
        let mut out = self.pump(model);
        if self.greeted && !welcome {
            if self.recoverable.len() != recovery {
                out.push(self.recovery_message());
            }
            if self.disk != disk {
                out.push(self.disk_message());
            }
        }
        out.push(match result {
            Ok(reply) => ServerMessage::Reply { id, reply },
            Err(error) => ServerMessage::Error {
                id: Some(id),
                error,
            },
        });
        if welcome {
            out.append(&mut self.queued);
        }
        out
    }

    /// The model's events since the last message, for changes made outside requests (a
    /// script, the file watcher's reload); nothing before `hello`.
    pub fn pump(&mut self, model: &mut EditorModel) -> Vec<ServerMessage> {
        let events = model.drain_events();
        if events.is_empty() || !self.greeted {
            return Vec::new();
        }
        vec![ServerMessage::Events { events }]
    }

    /// As [`Session::pump`], as text.
    pub fn pump_text(&mut self, model: &mut EditorModel) -> Vec<String> {
        self.pump(model).iter().map(to_text).collect()
    }
}

fn run(model: &mut EditorModel, request: Request) -> Result<Reply, EditError> {
    Ok(match request {
        Request::Hello { .. }
        | Request::Files
        | Request::Snapshot
        | Request::Recover { .. }
        | Request::DiscardRecovery
        | Request::KeepChanges { .. }
        | Request::Viewports { .. }
        | Request::MaterialPreviews { .. }
        | Request::CloseWindow
        | Request::SetFullscreen { .. }
        | Request::Quit { .. }
        | Request::CreateFolder { .. }
        | Request::NewAsset { .. }
        | Request::Rename { .. }
        | Request::Move { .. }
        | Request::Duplicate { .. }
        | Request::References { .. }
        | Request::Delete { .. } => unreachable!("handled by the session"),
        Request::Execute {
            command,
            arguments,
            merge_key: Some(key),
        } => Reply::Value {
            value: model.execute_merging(&command, &arguments, &key)?,
        },
        Request::Execute {
            command, arguments, ..
        } => Reply::Value {
            value: model.execute(&command, &arguments)?,
        },
        Request::Seal => {
            model.seal();
            Reply::Done
        }
        Request::Undo => Reply::Label {
            label: model.undo()?,
        },
        Request::Redo => Reply::Label {
            label: model.redo()?,
        },
        Request::Open { file } => Reply::Doc {
            doc: model.open(file)?,
        },
        Request::Close { doc } => {
            model.close(doc)?;
            Reply::Done
        }
        Request::Save { doc } => {
            model.save(doc)?;
            Reply::Done
        }
        Request::SaveAll => Reply::Docs {
            docs: model.save_all()?,
        },
        Request::Reload { doc } => {
            model.reload(doc)?;
            Reply::Done
        }
    })
}

impl Session {
    /// A content browser request, against the content folder.
    fn content_request(
        &mut self,
        model: &mut EditorModel,
        request: Request,
    ) -> Result<Reply, IpcError> {
        let Some(root) = self.content.clone() else {
            return Err(ipc_error(&EditError::Failed(
                "this session has no content folder".into(),
            )));
        };
        let mut c = Content { root: &root, model };
        let names = |names: Vec<String>| Reply::Names { names };
        let result = match request {
            Request::CreateFolder { name } => c.create_folder(&name).map(|()| Reply::Done),
            Request::NewAsset { name, root } => c.new_asset(&name, root).map(|n| names(vec![n])),
            Request::Rename { name, to } => c.rename(&name, &to).map(|n| names(vec![n])),
            Request::Move { names: n, folder } => c.move_into(&n, &folder).map(names),
            Request::Duplicate { name } => c.duplicate(&name).map(|n| names(vec![n])),
            Request::References { names: n } => c.references(&n).map(names),
            Request::Delete { names: n } => {
                let mut fallback = Trash(Box::new(content::delete_for_good));
                let trash = self.trash.as_mut().unwrap_or(&mut fallback);
                c.delete(&n, trash).map(|()| Reply::Done)
            }
            _ => unreachable!("only content requests come here"),
        };
        result.map_err(|e| ipc_error(&e))
    }
}

/// The files under `root` the model can open, by name, and those under `engine` (named
/// `Engine/...`).
fn files(
    model: &EditorModel,
    root: Option<&Path>,
    engine: Option<&Path>,
) -> Result<Reply, EditError> {
    fn walk(
        model: &EditorModel,
        dir: &Path,
        prefix: &str,
        out: &mut Vec<FileEntry>,
    ) -> Result<(), EditError> {
        let io = |error| EditError::Io {
            file: dir.to_path_buf(),
            error,
        };
        for entry in std::fs::read_dir(dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            let path = entry.path();
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.file_type().map_err(io)?.is_dir() {
                walk(model, &path, &format!("{name}/"), out)?;
            } else if model.can_open(&path) {
                let (format, guid) = header(&path);
                out.push(FileEntry {
                    name,
                    path,
                    format,
                    guid,
                    managed: None,
                });
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    let mut folders = Vec::new();
    if let Some(root) = root {
        walk(model, root, "", &mut files)?;
        files.sort_by(|a, b| a.name.cmp(&b.name));
        let managed = content::managed(root);
        for f in &mut files {
            f.managed = managed.get(&f.name).cloned();
        }
        folders = content::folders(root);
    }
    let mut engine_files = Vec::new();
    if let Some(engine) = engine.filter(|e| e.is_dir()) {
        walk(model, engine, fe_cook::ENGINE_MOUNT, &mut engine_files)?;
        engine_files.sort_by(|a, b| a.name.cmp(&b.name));
    }
    Ok(Reply::Files {
        root: root.map(Path::to_path_buf),
        files,
        folders,
        engine: engine_files,
    })
}

/// An intermediate file's `format` and `guid` (D-008 header), each `None` when unreadable: a
/// file that does not parse still lists, so it can be opened and its error seen.
fn header(file: &Path) -> (Option<String>, Option<Guid>) {
    #[derive(serde::Deserialize)]
    struct Header {
        format: Option<String>,
        guid: Option<String>,
    }
    let Ok(text) = std::fs::read_to_string(file) else {
        return (None, None);
    };
    match serde_json::from_str::<Header>(&text) {
        Ok(h) => (h.format, h.guid.and_then(|g| g.parse().ok())),
        Err(_) => (None, None),
    }
}

fn notice(text: String, error: bool) -> ServerMessage {
    ServerMessage::Notice { text, error }
}

fn display_name(file: &Path) -> String {
    file.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.display().to_string())
}

fn same_file(a: &Path, b: &Path) -> bool {
    std::path::absolute(a).ok() == std::path::absolute(b).ok()
}

impl Session {
    /// Queues a `material_previews` ask for the host, replacing an earlier one for `doc`.
    fn ask_previews(
        &mut self,
        model: &EditorModel,
        doc: DocId,
        key: u32,
        size: u32,
    ) -> Result<Reply, IpcError> {
        let file = model.file(doc).map_err(|e| ipc_error(&e))?;
        if file.extension().is_none_or(|e| e != "fmat") {
            return Err(bad_arguments(
                "material_previews",
                format!("{} is not a material", file.display()),
            ));
        }
        if size == 0 || size > MAX_PREVIEW_SIZE {
            return Err(bad_arguments(
                "material_previews",
                format!("thumbnails are 1 to {MAX_PREVIEW_SIZE} texels, not {size}"),
            ));
        }
        self.previews.retain(|a| a.doc != doc);
        self.previews.push(PreviewAsk { doc, key, size });
        Ok(Reply::Done)
    }
}

fn bad_arguments(command: &str, message: String) -> IpcError {
    ipc_error(&EditError::BadArguments {
        command: command.to_owned(),
        message,
    })
}

/// The model's state as the UI mirrors it, with no recovery or disk changes (see
/// [`Session::snapshot`] for the session's).
pub fn snapshot(model: &EditorModel) -> Snapshot {
    let documents = model
        .documents()
        .into_iter()
        .map(|doc| DocumentState {
            doc,
            file: model.file(doc).expect("listed").to_path_buf(),
            dirty: model.is_dirty(doc).expect("listed"),
            root: model.root(doc).expect("listed").clone(),
        })
        .collect();
    Snapshot {
        documents,
        selection: model.selection().to_vec(),
        undo: model.undo_label().map(str::to_owned),
        redo: model.redo_label().map(str::to_owned),
        commands: model.commands().cloned().collect(),
        recovery: Vec::new(),
        disk: Vec::new(),
        renderer: RendererState::default(),
    }
}

fn protocol_error(message: String) -> IpcError {
    IpcError {
        code: ErrorCode::Protocol,
        message,
        doc: None,
        path: None,
    }
}

/// An editor error as the UI sees it: a code, the message, and the document and path when
/// the error names them.
pub fn ipc_error(e: &EditError) -> IpcError {
    let (code, doc, path) = match e {
        EditError::Op { doc, error } => (ErrorCode::Op, Some(*doc), Some(error.path.clone())),
        EditError::Path(_) => (ErrorCode::Path, None, None),
        EditError::Invalid { doc, .. } => (ErrorCode::Invalid, *doc, None),
        EditError::UnknownDocument(doc) => (ErrorCode::UnknownDocument, Some(*doc), None),
        EditError::NotFound { doc, path } => (ErrorCode::NotFound, Some(*doc), Some(path.clone())),
        EditError::UnknownKind(_) => (ErrorCode::UnknownKind, None, None),
        EditError::Io { .. } => (ErrorCode::Io, None, None),
        EditError::Parse { .. } => (ErrorCode::Parse, None, None),
        EditError::UnknownCommand(_) => (ErrorCode::UnknownCommand, None, None),
        EditError::BadArguments { .. } => (ErrorCode::BadArguments, None, None),
        EditError::Failed(_) => (ErrorCode::Failed, None, None),
        EditError::HistoryMismatch(_) => (ErrorCode::HistoryMismatch, None, None),
    };
    IpcError {
        code,
        message: e.to_string(),
        doc,
        path,
    }
}

fn to_text(message: &ServerMessage) -> String {
    message.to_text()
}
