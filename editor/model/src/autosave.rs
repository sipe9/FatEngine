//! Autosave and crash recovery. Autosave never touches the user's files (they are under source
//! control): it writes the canonical text of every dirty document into an autosave folder,
//! with a manifest naming the file each copy belongs to and the disk version its changes were
//! made on. A clean exit discards the folder; after a crash the next session finds it and
//! offers to recover.
//!
//! - **Cheap to call often:** the editor calls [`EditorModel::autosave`] on a timer; only
//!   documents changed since their last autosave are written, and copies of documents that
//!   are clean again (saved, undone to their saved state, closed) are removed.
//! - **Crash safe:** copies and the manifest are each written through a temporary file and a
//!   rename, the manifest last, so a crash during autosave leaves the previous autosave whole.
//! - **Recovery is an edit:** [`EditorModel::recover`] opens the file and applies the
//!   autosaved content as one undoable transaction (the diff), so the recovered document is
//!   dirty and undo shows what the file holds. [`Recoverable::disk_changed`] warns that the
//!   file changed since (a pull, another editor): recovering then replaces that version.
//!
//! The folder belongs to one editor at a time: the editor checks for recoverable documents at
//! startup, before its first autosave.

use std::path::{Path as FilePath, PathBuf};

use serde::{Deserialize, Serialize};

use crate::diff::diff;
use crate::error::EditError;
use crate::model::{DocId, EditorModel, absolute, file_name, parse, write_atomically};

/// The manifest's `format`.
pub const AUTOSAVE_FORMAT: &str = "fe.editor_autosave";
const MANIFEST: &str = "autosave.json";

#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    format: String,
    entries: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestEntry {
    /// The document's file.
    file: PathBuf,
    /// The copy's name in the autosave folder.
    copy: String,
    /// The hash (hex) of the file the changes were made on; `None` for a document never
    /// saved.
    base: Option<String>,
}

/// A document an autosave folder can recover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Recoverable {
    /// The document's file.
    pub file: PathBuf,
    /// The autosaved copy.
    pub copy: PathBuf,
    /// The document had never been saved.
    pub new: bool,
    /// The file is not the version the autosaved changes were made on (it changed, appeared
    /// or was deleted since).
    pub disk_changed: bool,
}

fn io(file: &FilePath) -> impl FnOnce(std::io::Error) -> EditError + '_ {
    move |error| EditError::Io {
        file: file.to_path_buf(),
        error,
    }
}

fn read_manifest(dir: &FilePath) -> Result<Manifest, EditError> {
    let file = dir.join(MANIFEST);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Manifest::default()),
        Err(e) => return Err(io(&file)(e)),
    };
    let manifest: Manifest = serde_json::from_str(&text).map_err(|e| EditError::Parse {
        file: file.clone(),
        message: e.to_string(),
    })?;
    if manifest.format != AUTOSAVE_FORMAT {
        return Err(EditError::Parse {
            file,
            message: format!("format '{}', expected '{AUTOSAVE_FORMAT}'", manifest.format),
        });
    }
    Ok(manifest)
}

/// Removes a file, if it is there.
fn remove(file: &FilePath) -> Result<(), EditError> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io(file)(e)),
        _ => Ok(()),
    }
}

/// The documents an autosave folder holds (none if it has no manifest).
pub fn recoverable(dir: impl AsRef<FilePath>) -> Result<Vec<Recoverable>, EditError> {
    let dir = absolute(dir.as_ref());
    let manifest = read_manifest(&dir)?;
    let mut out = Vec::new();
    for entry in manifest.entries {
        let disk = match std::fs::read(&entry.file) {
            Ok(bytes) => Some(blake3::hash(&bytes).to_hex().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io(&entry.file)(e)),
        };
        out.push(Recoverable {
            copy: dir.join(&entry.copy),
            new: entry.base.is_none(),
            disk_changed: disk != entry.base,
            file: entry.file,
        });
    }
    Ok(out)
}

/// Deletes an autosave folder's copies and manifest (a clean exit, or recovery declined).
pub fn discard_autosave(dir: impl AsRef<FilePath>) -> Result<(), EditError> {
    let dir = dir.as_ref();
    for entry in read_manifest(dir)?.entries {
        remove(&dir.join(entry.copy))?;
    }
    remove(&dir.join(MANIFEST))
}

impl EditorModel {
    /// Writes the dirty documents' canonical text to `dir` (created if missing); returns how
    /// many copies were written. Copies already up to date are kept, and those of documents
    /// no longer dirty or open are removed. With nothing dirty the folder is left empty.
    pub fn autosave(&mut self, dir: impl AsRef<FilePath>) -> Result<usize, EditError> {
        let dir = absolute(dir.as_ref());
        let previous = read_manifest(&dir)?;
        let mut entries = Vec::new();
        let mut written = 0;
        for (id, d) in self.docs.iter_mut() {
            if !d.dirty() {
                d.autosaved = None;
                continue;
            }
            let copy = copy_name(*id, &d.file);
            if d.autosaved != Some(d.revision) || !dir.join(&copy).is_file() {
                let text = d
                    .kind
                    .to_text(&d.root)
                    .map_err(|message| EditError::Invalid {
                        doc: Some(*id),
                        file: d.file.clone(),
                        message,
                    })?;
                write_atomically(&dir.join(&copy), &text)?;
                d.autosaved = Some(d.revision);
                written += 1;
            }
            entries.push(ManifestEntry {
                file: d.file.clone(),
                copy,
                base: d.disk.map(|h| h.to_hex().to_string()),
            });
        }
        if entries.is_empty() {
            remove(&dir.join(MANIFEST))?;
        } else {
            let manifest = Manifest {
                format: AUTOSAVE_FORMAT.to_owned(),
                entries: entries.clone(),
            };
            let text = serde_json::to_string_pretty(&manifest).expect("a manifest serializes");
            write_atomically(&dir.join(MANIFEST), &(text + "\n"))?;
        }
        for old in previous.entries {
            if !entries.iter().any(|e| e.copy == old.copy) {
                remove(&dir.join(old.copy))?;
            }
        }
        Ok(written)
    }

    /// Recovers an autosaved document: opens its file (or creates the document if the file
    /// is gone or was never saved) and applies the autosaved content as one undoable
    /// transaction, `Recover <file name>`. The copy must pass the document's kind.
    pub fn recover(&mut self, recoverable: &Recoverable) -> Result<DocId, EditError> {
        let text = std::fs::read_to_string(&recoverable.copy).map_err(io(&recoverable.copy))?;
        let root = parse(&recoverable.copy, &text)?;
        if !recoverable.file.is_file() && self.find(&recoverable.file).is_none() {
            return self.create(&recoverable.file, root);
        }
        let doc = self.open(&recoverable.file)?;
        let ops = diff(self.root(doc)?, &root);
        let label = format!("Recover {}", file_name(&recoverable.file));
        self.transact(&label, |tx| {
            ops.into_iter().try_for_each(|op| tx.apply(doc, op))
        })?;
        Ok(doc)
    }
}

/// The copy's name: unique per document in the session, readable in the folder.
fn copy_name(doc: DocId, file: &FilePath) -> String {
    format!("{}-{}", doc.0, file_name(file))
}
