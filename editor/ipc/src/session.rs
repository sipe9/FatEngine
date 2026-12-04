//! A UI's session with the editor core: turns request text into reply texts against the
//! [`EditorModel`]. It knows no transport: the editor host passes it what the web view posts
//! and posts back what it returns.
//!
//! The session is the model's event consumer: it drains the model's events after each request
//! (and in [`Session::pump`], after work outside requests) and forwards them. Before `hello`
//! nothing is forwarded, since the snapshot `hello` answers with already holds it all.

use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_editor_model::{EditError, EditorModel};

use crate::protocol::{
    ClientMessage, DocumentState, ErrorCode, FileEntry, IpcError, PROTOCOL_VERSION, Reply, Request,
    ServerMessage, Snapshot,
};

/// One UI's session.
#[derive(Debug, Default)]
pub struct Session {
    greeted: bool,
    /// The project's content folder, which `files` lists.
    content: Option<PathBuf>,
}

impl Session {
    pub fn new() -> Session {
        Session::default()
    }

    /// A session whose `files` request lists this folder.
    pub fn with_content(dir: impl AsRef<Path>) -> Session {
        let dir = dir.as_ref();
        Session {
            greeted: false,
            content: Some(std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf())),
        }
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
        let result = match request {
            Request::Hello { protocol } if protocol == PROTOCOL_VERSION => {
                // The snapshot holds every change so far: start the event stream after it.
                model.drain_events();
                self.greeted = true;
                Ok(Reply::Welcome {
                    protocol,
                    snapshot: snapshot(model),
                })
            }
            Request::Hello { protocol } => {
                self.greeted = false;
                Err(protocol_error(format!(
                    "the UI speaks protocol {protocol}, the core {PROTOCOL_VERSION}"
                )))
            }
            _ if !self.greeted => Err(protocol_error("the first request must be hello".into())),
            Request::Files => files(model, self.content.as_deref()).map_err(|e| ipc_error(&e)),
            request => run(model, request).map_err(|e| ipc_error(&e)),
        };
        let mut out = self.pump(model);
        out.push(match result {
            Ok(reply) => ServerMessage::Reply { id, reply },
            Err(error) => ServerMessage::Error {
                id: Some(id),
                error,
            },
        });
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
        Request::Hello { .. } | Request::Files => unreachable!("handled by the session"),
        Request::Snapshot => Reply::Snapshot {
            snapshot: snapshot(model),
        },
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

/// The files under `root` the model can open, by name.
fn files(model: &EditorModel, root: Option<&Path>) -> Result<Reply, EditError> {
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
                });
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    if let Some(root) = root {
        walk(model, root, "", &mut files)?;
        files.sort_by(|a, b| a.name.cmp(&b.name));
    }
    Ok(Reply::Files {
        root: root.map(Path::to_path_buf),
        files,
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

/// The model's state as the UI mirrors it.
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
    serde_json::to_string(message).expect("messages serialize")
}
