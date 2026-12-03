use std::fmt;
use std::path::PathBuf;

use crate::model::DocId;
use crate::op::OpError;
use crate::path::{Path, PathError};

/// An editor operation failed. Failed transactions change nothing.
#[derive(Debug)]
pub enum EditError {
    /// An op did not fit the document.
    Op {
        doc: DocId,
        error: OpError,
    },
    /// Text that is not a JSON Pointer.
    Path(PathError),
    /// The edit would leave a document its kind rejects (it was rolled back).
    Invalid {
        doc: Option<DocId>,
        file: PathBuf,
        message: String,
    },
    UnknownDocument(DocId),
    /// No node at a path that must name one (a selection item).
    NotFound {
        doc: DocId,
        path: Path,
    },
    /// No document kind is registered for the file's extension.
    UnknownKind(PathBuf),
    Io {
        file: PathBuf,
        error: std::io::Error,
    },
    Parse {
        file: PathBuf,
        message: String,
    },
    UnknownCommand(String),
    BadArguments {
        command: String,
        message: String,
    },
    /// A command's own failure.
    Failed(String),
    /// Undo or redo could not be applied: the history did not match the documents (a bug;
    /// the history was cleared and the documents were left as they were).
    HistoryMismatch(OpError),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::Op { doc, error } => write!(f, "{doc}: {error}"),
            EditError::Path(e) => e.fmt(f),
            EditError::Invalid { file, message, .. } => {
                write!(f, "{}: {message}", file.display())
            }
            EditError::UnknownDocument(doc) => write!(f, "{doc} is not open"),
            EditError::NotFound { doc, path } => write!(f, "{doc}: nothing at '{path}'"),
            EditError::UnknownKind(file) => {
                write!(f, "{}: no editor for this file type", file.display())
            }
            EditError::Io { file, error } => write!(f, "{}: {error}", file.display()),
            EditError::Parse { file, message } => write!(f, "{}: {message}", file.display()),
            EditError::UnknownCommand(name) => write!(f, "no command '{name}'"),
            EditError::BadArguments { command, message } => write!(f, "{command}: {message}"),
            EditError::Failed(message) => f.write_str(message),
            EditError::HistoryMismatch(e) => {
                write!(f, "the undo history did not match the document ({e})")
            }
        }
    }
}

impl std::error::Error for EditError {}

impl From<PathError> for EditError {
    fn from(e: PathError) -> EditError {
        EditError::Path(e)
    }
}
