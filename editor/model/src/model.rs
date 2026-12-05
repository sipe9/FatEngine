//! The editor model: open documents, the transactions that change them, and the undo history.
//!
//! - **One way to change a document:** a [`Transaction`] (from [`EditorModel::transact`], or a
//!   command) applies [`Op`]s. When it ends, the documents it touched are checked by their
//!   kinds; an error anywhere rolls every op back, so a transaction is all or nothing.
//! - **Undo/redo:** each transaction is one history entry holding its ops and their inverses,
//!   across any number of documents. Continuous edits (a gizmo drag, a slider) pass a merge
//!   key and fold into one entry until [`EditorModel::seal`] (or anything else) ends it.
//! - **Dirty tracking:** each document keeps the stack of entries that made its current
//!   state; it is dirty when the top is not the one it was saved at, so undoing back to the
//!   saved state makes it clean again.
//! - **Events:** every change is queued as an [`Event`] (the ops applied, per document), the
//!   state diffs the UI and scripts follow ([`EditorModel::drain_events`]).
//! - **Selection** ([`crate::selection`]) is changed by transactions too, restored by undo and
//!   redo, and kept valid as ops move or remove what it points at.
//! - **Files on disk:** the model remembers the bytes it last read or wrote per document, so
//!   it can tell which files changed under it ([`EditorModel::disk_changes`]); reloading one
//!   ([`EditorModel::reload`]) is an undoable transaction of the diff.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path as FilePath, PathBuf};
use std::sync::Arc;

use fe_reflect::Reflect;
use serde::{Deserialize, Serialize};

use crate::diff::diff;
use crate::error::EditError;
use crate::kind::DocumentKind;
use crate::node::Node;
use crate::op::Op;
use crate::path::{Path, PathError};
use crate::selection::{self, Item};

/// An open document, for the life of the model (ids are not reused).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Reflect,
)]
#[serde(transparent)]
pub struct DocId(pub u32);

impl fmt::Display for DocId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "document {}", self.0)
    }
}

/// Something that happened to the model, in order.
///
/// The events are a complete log: from a snapshot of the documents, the selection and the
/// undo labels, applying the events that followed it gives the model's state, with nothing
/// else to ask for. That is what the editor UI mirrors (`fe_editor_ipc`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// A document was opened or created (clean; a created one is followed by `dirty_changed`).
    Opened {
        doc: DocId,
        file: PathBuf,
        /// Its content as opened.
        root: Node,
    },
    Closed {
        doc: DocId,
    },
    /// A document's file was moved or renamed ([`EditorModel::relocate`]): it saves to
    /// `file` now.
    Moved {
        doc: DocId,
        file: PathBuf,
    },
    /// Ops applied to a document (by a transaction, undo or redo), in order.
    Changed {
        doc: DocId,
        ops: Vec<Op>,
    },
    Saved {
        doc: DocId,
    },
    DirtyChanged {
        doc: DocId,
        dirty: bool,
    },
    /// What undo and redo would do changed (or may have): their labels now.
    HistoryChanged {
        undo: Option<String>,
        redo: Option<String>,
    },
    /// The selection changed (by a transaction, an edit moving or removing what it pointed
    /// at, undo, redo or closing a document); the whole new selection.
    SelectionChanged {
        selection: Vec<Item>,
    },
}

/// How a document's file differs from what the model last read or wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
pub enum DiskChange {
    /// Different bytes (or, for a document never saved, a file that appeared).
    Modified,
    Deleted,
}

/// Text or a parsed path, for the editing calls.
pub trait AsPath {
    fn as_path(&self) -> Result<Path, PathError>;
}

impl AsPath for str {
    fn as_path(&self) -> Result<Path, PathError> {
        Path::parse(self)
    }
}

impl AsPath for String {
    fn as_path(&self) -> Result<Path, PathError> {
        Path::parse(self)
    }
}

impl AsPath for Path {
    fn as_path(&self) -> Result<Path, PathError> {
        Ok(self.clone())
    }
}

/// Undo entries kept by default (the oldest go first).
pub const DEFAULT_HISTORY_LIMIT: usize = 1000;

pub(crate) struct Document {
    pub(crate) file: PathBuf,
    pub(crate) kind: Arc<dyn DocumentKind>,
    pub(crate) root: Node,
    /// The history entries that made the current state, oldest first; 0 is the state the
    /// document was opened or created in.
    states: Vec<u64>,
    /// The state last saved (or opened from disk); `None` for a new, never saved document.
    saved: Option<u64>,
    /// The hash of the file's bytes as the model last read or wrote them; `None` until the
    /// document is first saved.
    pub(crate) disk: Option<blake3::Hash>,
    /// Counts every change to the content (merged edits included).
    pub(crate) revision: u64,
    /// The revision last written by autosave (`None`: nothing autosaved since it was clean).
    pub(crate) autosaved: Option<u64>,
}

impl Document {
    pub(crate) fn state(&self) -> u64 {
        *self.states.last().expect("a document always has a state")
    }

    pub(crate) fn dirty(&self) -> bool {
        self.saved != Some(self.state())
    }
}

#[derive(Debug, Clone)]
struct Applied {
    doc: DocId,
    forward: Op,
    inverse: Op,
}

struct Entry {
    id: u64,
    label: String,
    merge_key: Option<String>,
    ops: Vec<Applied>,
    /// The selection before the entry's first transaction and after its last.
    selection_before: Vec<Item>,
    selection_after: Vec<Item>,
}

impl Entry {
    fn docs(&self) -> Vec<DocId> {
        unique_docs(self.ops.iter().map(|a| a.doc))
    }
}

fn unique_docs(docs: impl Iterator<Item = DocId>) -> Vec<DocId> {
    let mut out: Vec<DocId> = Vec::new();
    for doc in docs {
        if !out.contains(&doc) {
            out.push(doc);
        }
    }
    out
}

/// The ops of `ops` per document, documents in first-touch order.
fn group_by_doc(ops: impl Iterator<Item = (DocId, Op)>) -> Vec<(DocId, Vec<Op>)> {
    let mut out: Vec<(DocId, Vec<Op>)> = Vec::new();
    for (doc, op) in ops {
        match out.iter_mut().find(|(d, _)| *d == doc) {
            Some((_, list)) => list.push(op),
            None => out.push((doc, vec![op])),
        }
    }
    out
}

/// A command's handler: runs inside the command's transaction, takes its arguments and
/// returns its result (both JSON).
pub type Handler =
    Arc<dyn Fn(&mut Transaction<'_>, &Node) -> Result<Node, EditError> + Send + Sync>;

/// A named, scriptable edit: what the UI, Python and MCP tools call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
pub struct CommandInfo {
    /// Dotted name (`doc.set`).
    pub name: String,
    /// The undo history's label (`Set Value`).
    pub label: String,
    pub description: String,
    /// The arguments, described for people and agents.
    pub arguments: String,
}

struct Command {
    info: CommandInfo,
    handler: Handler,
}

/// The editor's documents, history and commands. Single-threaded: the editor core owns it
/// and everything else (UI, scripts, agents) reaches it through commands.
pub struct EditorModel {
    kinds: BTreeMap<String, Arc<dyn DocumentKind>>,
    pub(crate) docs: BTreeMap<DocId, Document>,
    next_doc: u32,
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    next_entry: u64,
    /// The top undo entry still takes merges.
    merge_open: bool,
    history_limit: usize,
    events: Vec<Event>,
    commands: BTreeMap<String, Command>,
    selection: Vec<Item>,
}

impl fmt::Debug for EditorModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditorModel")
            .field("kinds", &self.kinds.keys().collect::<Vec<_>>())
            .field("documents", &self.docs.len())
            .field("undo", &self.undo.len())
            .field("redo", &self.redo.len())
            .field("commands", &self.commands.len())
            .field("selection", &self.selection.len())
            .finish_non_exhaustive()
    }
}

impl Default for EditorModel {
    fn default() -> EditorModel {
        EditorModel::new()
    }
}

impl EditorModel {
    /// A model with the built-in commands ([`crate::builtin`]) and no document kinds.
    pub fn new() -> EditorModel {
        let mut model = EditorModel {
            kinds: BTreeMap::new(),
            docs: BTreeMap::new(),
            next_doc: 1,
            undo: Vec::new(),
            redo: Vec::new(),
            next_entry: 1,
            merge_open: false,
            history_limit: DEFAULT_HISTORY_LIMIT,
            events: Vec::new(),
            commands: BTreeMap::new(),
            selection: Vec::new(),
        };
        crate::builtin::register(&mut model);
        model
    }

    /// Registers a document kind for its extension (replacing any before it).
    pub fn register_kind(&mut self, kind: Arc<dyn DocumentKind>) {
        self.kinds.insert(kind.extension().to_owned(), kind);
    }

    /// A kind is registered for the file's extension, so `open` would try it.
    pub fn can_open(&self, file: &FilePath) -> bool {
        self.kind_for(file).is_ok()
    }

    fn kind_for(&self, file: &FilePath) -> Result<Arc<dyn DocumentKind>, EditError> {
        file.extension()
            .and_then(|e| self.kinds.get(e.to_str()?))
            .cloned()
            .ok_or_else(|| EditError::UnknownKind(file.to_path_buf()))
    }

    // ----------------------------------------------------------------------------------
    // Documents

    /// Opens an intermediate asset (or returns the document already open for it). It must
    /// pass its kind's check.
    pub fn open(&mut self, file: impl AsRef<FilePath>) -> Result<DocId, EditError> {
        let file = absolute(file.as_ref());
        if let Some(doc) = self.find(&file) {
            return Ok(doc);
        }
        let kind = self.kind_for(&file)?;
        let text = std::fs::read_to_string(&file).map_err(|error| EditError::Io {
            file: file.clone(),
            error,
        })?;
        let (root, upgraded) = upgrade(&*kind, parse(&file, &text)?, &file)?;
        let disk = blake3::hash(text.as_bytes());
        let doc = self.add(file, kind, root, Some(disk))?;
        if upgraded {
            self.docs.get_mut(&doc).expect("added").saved = None;
            self.events.push(Event::DirtyChanged { doc, dirty: true });
        }
        Ok(doc)
    }

    /// A new document for `file` (not written until saved): dirty from the start.
    pub fn create(&mut self, file: impl AsRef<FilePath>, root: Node) -> Result<DocId, EditError> {
        let file = absolute(file.as_ref());
        if self.find(&file).is_some() {
            return Err(EditError::Failed(format!(
                "{} is already open",
                file.display()
            )));
        }
        let kind = self.kind_for(&file)?;
        let doc = self.add(file, kind, root, None)?;
        self.events.push(Event::DirtyChanged { doc, dirty: true });
        Ok(doc)
    }

    /// Writes a new file from `root`, checked and in canonical text as a save would write it,
    /// without opening it: no document, no events (the content browser's new assets).
    pub fn write_new(&self, file: impl AsRef<FilePath>, root: &Node) -> Result<(), EditError> {
        let file = absolute(file.as_ref());
        if self.find(&file).is_some() {
            return Err(EditError::Failed(format!(
                "{} is already open",
                file.display()
            )));
        }
        let kind = self.kind_for(&file)?;
        let invalid = |message| EditError::Invalid {
            doc: None,
            file: file.clone(),
            message,
        };
        kind.check(root, &file).map_err(invalid)?;
        let text = kind.to_text(root).map_err(invalid)?;
        write_atomically(&file, &text)?;
        Ok(())
    }

    fn add(
        &mut self,
        file: PathBuf,
        kind: Arc<dyn DocumentKind>,
        root: Node,
        disk: Option<blake3::Hash>,
    ) -> Result<DocId, EditError> {
        kind.check(&root, &file)
            .map_err(|message| EditError::Invalid {
                doc: None,
                file: file.clone(),
                message,
            })?;
        let doc = DocId(self.next_doc);
        self.next_doc += 1;
        self.docs.insert(
            doc,
            Document {
                file,
                kind,
                root,
                states: vec![0],
                saved: disk.map(|_| 0),
                disk,
                revision: 0,
                autosaved: None,
            },
        );
        let d = &self.docs[&doc];
        self.events.push(Event::Opened {
            doc,
            file: d.file.clone(),
            root: d.root.clone(),
        });
        Ok(doc)
    }

    /// Writes a document's canonical text (atomically: a temporary file, then a rename).
    pub fn save(&mut self, doc: DocId) -> Result<(), EditError> {
        let d = self.doc(doc)?;
        let text = d
            .kind
            .to_text(&d.root)
            .map_err(|message| EditError::Invalid {
                doc: Some(doc),
                file: d.file.clone(),
                message,
            })?;
        write_atomically(&d.file, &text)?;
        let d = self.docs.get_mut(&doc).expect("checked above");
        let was_dirty = d.dirty();
        d.saved = Some(d.state());
        d.disk = Some(blake3::hash(text.as_bytes()));
        self.merge_open = false;
        self.events.push(Event::Saved { doc });
        if was_dirty {
            self.events.push(Event::DirtyChanged { doc, dirty: false });
        }
        Ok(())
    }

    /// Saves every dirty document; returns the ones saved. Stops at the first failure.
    pub fn save_all(&mut self) -> Result<Vec<DocId>, EditError> {
        let dirty: Vec<DocId> = self
            .docs
            .iter()
            .filter(|(_, d)| d.dirty())
            .map(|(id, _)| *id)
            .collect();
        for doc in &dirty {
            self.save(*doc)?;
        }
        Ok(dirty)
    }

    /// Closes a document, unsaved changes and all. Its history goes with it: entries that
    /// touched it, and every entry older than one that touched it together with other
    /// documents (those could no longer be undone in order).
    pub fn close(&mut self, doc: DocId) -> Result<(), EditError> {
        self.doc(doc)?;
        self.docs.remove(&doc);
        let shared = |e: &Entry| {
            let docs = e.docs();
            docs.contains(&doc) && docs.len() > 1
        };
        if let Some(last) = self.undo.iter().rposition(shared) {
            self.undo.drain(..=last);
        }
        self.undo.retain(|e| !e.docs().contains(&doc));
        if self.redo.iter().any(shared) {
            self.redo.clear();
        }
        self.redo.retain(|e| !e.docs().contains(&doc));
        self.merge_open = false;
        self.events.push(Event::Closed { doc });
        self.history_changed();
        let before = self.selection.clone();
        self.selection.retain(|i| i.doc != doc);
        self.selection_changed(&before);
        Ok(())
    }

    fn doc(&self, doc: DocId) -> Result<&Document, EditError> {
        self.docs.get(&doc).ok_or(EditError::UnknownDocument(doc))
    }

    /// The open documents.
    pub fn documents(&self) -> Vec<DocId> {
        self.docs.keys().copied().collect()
    }

    /// The document open for `file`, if any.
    pub fn find(&self, file: impl AsRef<FilePath>) -> Option<DocId> {
        let file = absolute(file.as_ref());
        self.docs
            .iter()
            .find(|(_, d)| d.file == file)
            .map(|(id, _)| *id)
    }

    pub fn file(&self, doc: DocId) -> Result<&FilePath, EditError> {
        Ok(&self.doc(doc)?.file)
    }

    pub fn root(&self, doc: DocId) -> Result<&Node, EditError> {
        Ok(&self.doc(doc)?.root)
    }

    /// The node at `path` in a document (`None` if there is none).
    pub fn get(
        &self,
        doc: DocId,
        path: &(impl AsPath + ?Sized),
    ) -> Result<Option<&Node>, EditError> {
        Ok(self.doc(doc)?.root.get(&path.as_path()?))
    }

    pub fn is_dirty(&self, doc: DocId) -> Result<bool, EditError> {
        Ok(self.doc(doc)?.dirty())
    }

    /// The text saving would write now.
    pub fn text(&self, doc: DocId) -> Result<String, EditError> {
        let d = self.doc(doc)?;
        d.kind
            .to_text(&d.root)
            .map_err(|message| EditError::Invalid {
                doc: Some(doc),
                file: d.file.clone(),
                message,
            })
    }

    // ----------------------------------------------------------------------------------
    // Transactions

    /// Runs `edit` as one undoable transaction labelled `label`. If `edit` fails, or leaves a
    /// touched document invalid, every op is rolled back and the error returned. A
    /// transaction that applies no ops leaves no history entry.
    pub fn transact<R>(
        &mut self,
        label: &str,
        edit: impl FnOnce(&mut Transaction<'_>) -> Result<R, EditError>,
    ) -> Result<R, EditError> {
        self.run(label, None, None, edit)
    }

    /// As [`EditorModel::transact`], merged into the previous entry if that one has the same
    /// `key` and nothing has happened since (no undo, redo, save, seal or other
    /// transaction): a drag is one undo step.
    pub fn transact_merging<R>(
        &mut self,
        label: &str,
        key: &str,
        edit: impl FnOnce(&mut Transaction<'_>) -> Result<R, EditError>,
    ) -> Result<R, EditError> {
        self.run(label, Some(key), None, edit)
    }

    /// Ends merging: the next transaction starts a new entry (the end of a drag).
    pub fn seal(&mut self) {
        self.merge_open = false;
    }

    /// Runs a transaction. `saves`: the document's new state is what its file holds (a
    /// reload), so it ends clean.
    fn run<R>(
        &mut self,
        label: &str,
        merge_key: Option<&str>,
        saves: Option<DocId>,
        edit: impl FnOnce(&mut Transaction<'_>) -> Result<R, EditError>,
    ) -> Result<R, EditError> {
        let selection_before = self.selection.clone();
        let mut tx = Transaction {
            docs: &mut self.docs,
            selection: &mut self.selection,
            applied: Vec::new(),
        };
        let result = edit(&mut tx);
        let applied = std::mem::take(&mut tx.applied);
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                rollback(&mut self.docs, &applied);
                self.selection = selection_before;
                return Err(e);
            }
        };
        if applied.is_empty() {
            self.selection_changed(&selection_before);
            return Ok(value);
        }
        let touched = unique_docs(applied.iter().map(|a| a.doc));
        for doc in &touched {
            let d = &self.docs[doc];
            if let Err(message) = d.kind.check(&d.root, &d.file) {
                let file = d.file.clone();
                rollback(&mut self.docs, &applied);
                self.selection = selection_before;
                return Err(EditError::Invalid {
                    doc: Some(*doc),
                    file,
                    message,
                });
            }
        }
        self.record(label, merge_key, saves, applied, &touched, selection_before);
        Ok(value)
    }

    fn record(
        &mut self,
        label: &str,
        merge_key: Option<&str>,
        saves: Option<DocId>,
        applied: Vec<Applied>,
        touched: &[DocId],
        selection_before: Vec<Item>,
    ) {
        let dirty_before: Vec<bool> = touched.iter().map(|d| self.docs[d].dirty()).collect();
        let changes = group_by_doc(applied.iter().map(|a| (a.doc, a.forward.clone())));
        let merge = self.merge_open
            && merge_key.is_some()
            && self
                .undo
                .last()
                .is_some_and(|e| e.merge_key.as_deref() == merge_key);
        if merge {
            let entry = self.undo.last_mut().expect("checked above");
            let before = entry.docs();
            for doc in touched {
                if !before.contains(doc) {
                    self.docs
                        .get_mut(doc)
                        .expect("touched")
                        .states
                        .push(entry.id);
                }
            }
            entry.ops.extend(applied);
            entry.selection_after = self.selection.clone();
        } else {
            let id = self.next_entry;
            self.next_entry += 1;
            for doc in touched {
                self.docs.get_mut(doc).expect("touched").states.push(id);
            }
            self.undo.push(Entry {
                id,
                label: label.to_owned(),
                merge_key: merge_key.map(str::to_owned),
                ops: applied,
                selection_before: selection_before.clone(),
                selection_after: self.selection.clone(),
            });
            if self.undo.len() > self.history_limit {
                let excess = self.undo.len() - self.history_limit;
                self.undo.drain(..excess);
            }
        }
        for doc in touched {
            self.docs.get_mut(doc).expect("touched").revision += 1;
        }
        if let Some(doc) = saves {
            let d = self.docs.get_mut(&doc).expect("touched");
            d.saved = Some(d.state());
        }
        self.merge_open = merge_key.is_some();
        self.redo.clear();
        for (doc, ops) in changes {
            self.events.push(Event::Changed { doc, ops });
        }
        self.selection_changed(&selection_before);
        self.push_dirty_changes(touched, &dirty_before);
        self.history_changed();
    }

    /// Queues [`Event::HistoryChanged`] with the labels undo and redo have now.
    fn history_changed(&mut self) {
        self.events.push(Event::HistoryChanged {
            undo: self.undo_label().map(str::to_owned),
            redo: self.redo_label().map(str::to_owned),
        });
    }

    /// Queues [`Event::SelectionChanged`] if the selection is not `before`.
    fn selection_changed(&mut self, before: &[Item]) {
        if self.selection != before {
            self.events.push(Event::SelectionChanged {
                selection: self.selection.clone(),
            });
        }
    }

    /// Makes `items` the selection, less what no longer exists (an entry's snapshot).
    fn restore_selection(&mut self, items: &[Item]) {
        let before = std::mem::take(&mut self.selection);
        self.selection = items
            .iter()
            .filter(|i| {
                self.docs
                    .get(&i.doc)
                    .is_some_and(|d| d.root.get(&i.path).is_some())
            })
            .cloned()
            .collect();
        self.selection_changed(&before);
    }

    fn push_dirty_changes(&mut self, docs: &[DocId], before: &[bool]) {
        for (doc, was) in docs.iter().zip(before) {
            let dirty = self.docs[doc].dirty();
            if dirty != *was {
                self.events.push(Event::DirtyChanged { doc: *doc, dirty });
            }
        }
    }

    // ----------------------------------------------------------------------------------
    // History

    /// Undoes the last entry; returns its label (`None` with nothing to undo).
    pub fn undo(&mut self) -> Result<Option<String>, EditError> {
        let Some(mut entry) = self.undo.pop() else {
            return Ok(None);
        };
        self.merge_open = false;
        let docs = entry.docs();
        let dirty_before: Vec<bool> = docs.iter().map(|d| self.docs[d].dirty()).collect();
        let mut done: Vec<(usize, Op)> = Vec::new();
        for (i, a) in entry.ops.iter().enumerate().rev() {
            let root = &mut self
                .docs
                .get_mut(&a.doc)
                .expect("history holds open documents")
                .root;
            match a.inverse.apply(root) {
                Ok(forward) => done.push((i, forward)),
                Err(e) => return Err(self.mismatch(e, &entry, &done)),
            }
        }
        let changes = group_by_doc(
            done.iter()
                .map(|(i, _)| (entry.ops[*i].doc, entry.ops[*i].inverse.clone())),
        );
        for (i, forward) in done {
            entry.ops[i].forward = forward;
        }
        for doc in &docs {
            let d = self.docs.get_mut(doc).expect("open");
            debug_assert_eq!(d.states.last(), Some(&entry.id));
            d.states.pop();
            d.revision += 1;
        }
        for (doc, ops) in changes {
            self.events.push(Event::Changed { doc, ops });
        }
        self.restore_selection(&entry.selection_before);
        self.push_dirty_changes(&docs, &dirty_before);
        let label = entry.label.clone();
        self.redo.push(entry);
        self.history_changed();
        Ok(Some(label))
    }

    /// Redoes the last undone entry; returns its label (`None` with nothing to redo).
    pub fn redo(&mut self) -> Result<Option<String>, EditError> {
        let Some(mut entry) = self.redo.pop() else {
            return Ok(None);
        };
        self.merge_open = false;
        let docs = entry.docs();
        let dirty_before: Vec<bool> = docs.iter().map(|d| self.docs[d].dirty()).collect();
        let mut done: Vec<(usize, Op)> = Vec::new();
        for (i, a) in entry.ops.iter().enumerate() {
            let root = &mut self
                .docs
                .get_mut(&a.doc)
                .expect("history holds open documents")
                .root;
            match a.forward.apply(root) {
                Ok(inverse) => done.push((i, inverse)),
                Err(e) => return Err(self.mismatch(e, &entry, &done)),
            }
        }
        let changes = group_by_doc(
            done.iter()
                .map(|(i, _)| (entry.ops[*i].doc, entry.ops[*i].forward.clone())),
        );
        for (i, inverse) in done {
            entry.ops[i].inverse = inverse;
        }
        for doc in &docs {
            let d = self.docs.get_mut(doc).expect("open");
            d.states.push(entry.id);
            d.revision += 1;
        }
        for (doc, ops) in changes {
            self.events.push(Event::Changed { doc, ops });
        }
        self.restore_selection(&entry.selection_after);
        self.push_dirty_changes(&docs, &dirty_before);
        let label = entry.label.clone();
        self.undo.push(entry);
        self.history_changed();
        Ok(Some(label))
    }

    /// Undo or redo failed part way: puts back what was done, clears the history.
    fn mismatch(
        &mut self,
        error: crate::op::OpError,
        entry: &Entry,
        done: &[(usize, Op)],
    ) -> EditError {
        for (i, op) in done.iter().rev() {
            let root = &mut self.docs.get_mut(&entry.ops[*i].doc).expect("open").root;
            // `op` re-does what the failed pass undid (or the other way round).
            let _ = op.apply(root);
        }
        self.undo.clear();
        self.redo.clear();
        self.history_changed();
        let selection = self.selection.clone();
        self.restore_selection(&selection);
        EditError::HistoryMismatch(error)
    }

    /// The label undo would undo.
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|e| e.label.as_str())
    }

    /// The label redo would redo.
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|e| e.label.as_str())
    }

    /// The undo history's labels, oldest first.
    pub fn history(&self) -> Vec<&str> {
        self.undo.iter().map(|e| e.label.as_str()).collect()
    }

    pub fn set_history_limit(&mut self, entries: usize) {
        self.history_limit = entries.max(1);
        if self.undo.len() > self.history_limit {
            let excess = self.undo.len() - self.history_limit;
            self.undo.drain(..excess);
        }
    }

    // ----------------------------------------------------------------------------------
    // Events

    /// The events since the last call, in order.
    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    // ----------------------------------------------------------------------------------
    // Commands

    /// Registers a command (replacing one of the same name).
    pub fn register_command(&mut self, info: CommandInfo, handler: Handler) {
        self.commands
            .insert(info.name.clone(), Command { info, handler });
    }

    /// The registered commands, by name.
    pub fn commands(&self) -> impl Iterator<Item = &CommandInfo> {
        self.commands.values().map(|c| &c.info)
    }

    /// Runs a command as one transaction labelled with its label.
    pub fn execute(&mut self, name: &str, arguments: &Node) -> Result<Node, EditError> {
        self.execute_with(name, arguments, None)
    }

    /// As [`EditorModel::execute`], merging as [`EditorModel::transact_merging`] does.
    pub fn execute_merging(
        &mut self,
        name: &str,
        arguments: &Node,
        key: &str,
    ) -> Result<Node, EditError> {
        self.execute_with(name, arguments, Some(key))
    }

    fn execute_with(
        &mut self,
        name: &str,
        arguments: &Node,
        key: Option<&str>,
    ) -> Result<Node, EditError> {
        let command = self
            .commands
            .get(name)
            .ok_or_else(|| EditError::UnknownCommand(name.to_owned()))?;
        let handler = command.handler.clone();
        let label = command.info.label.clone();
        self.run(&label, key, None, |tx| handler(tx, arguments))
    }

    // ----------------------------------------------------------------------------------
    // Selection

    /// The selection, in order; the last item is the primary one.
    pub fn selection(&self) -> &[Item] {
        &self.selection
    }

    /// Replaces the selection (each item must name an existing node). Not an undo step.
    pub fn select(&mut self, items: impl IntoIterator<Item = Item>) -> Result<(), EditError> {
        self.transact("Select", |tx| tx.select(items))
    }

    /// The document's file was moved or renamed (the content browser moved it, its sidecars
    /// and any `name` that follows the file name): the document is `file`'s now. The file is
    /// read again and its content replaces the document's without an undo step (the history
    /// stays), and the document stays clean. Refused for a document with unsaved changes, and
    /// when `file` is open as another document or does not load.
    pub fn relocate(&mut self, doc: DocId, file: impl AsRef<FilePath>) -> Result<(), EditError> {
        let file = absolute(file.as_ref());
        let d = self.doc(doc)?;
        if d.dirty() {
            return Err(EditError::Failed(format!(
                "{} has unsaved changes",
                file_name(&d.file)
            )));
        }
        if self.find(&file).is_some_and(|other| other != doc) {
            return Err(EditError::Failed(format!(
                "{} is already open",
                file.display()
            )));
        }
        let text = std::fs::read_to_string(&file).map_err(|error| EditError::Io {
            file: file.clone(),
            error,
        })?;
        let (root, _) = upgrade(&*d.kind, parse(&file, &text)?, &file)?;
        d.kind
            .check(&root, &file)
            .map_err(|message| EditError::Invalid {
                doc: Some(doc),
                file: file.clone(),
                message,
            })?;
        let ops = diff(&d.root, &root);
        let d = self.docs.get_mut(&doc).expect("checked above");
        d.file = file.clone();
        d.root = root;
        d.disk = Some(blake3::hash(text.as_bytes()));
        if !ops.is_empty() {
            d.revision += 1;
        }
        self.merge_open = false;
        self.events.push(Event::Moved { doc, file });
        if !ops.is_empty() {
            self.events.push(Event::Changed { doc, ops });
        }
        Ok(())
    }

    // ----------------------------------------------------------------------------------
    // Files on disk

    /// How a document's file differs from what the model last read or wrote (`None`: it
    /// does not). The editor asks when its file watcher reports the file; saving from the
    /// model itself is not a change.
    pub fn disk_change(&self, doc: DocId) -> Result<Option<DiskChange>, EditError> {
        let d = self.doc(doc)?;
        match std::fs::read(&d.file) {
            Ok(bytes) => Ok((d.disk != Some(blake3::hash(&bytes))).then_some(DiskChange::Modified)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(d.disk.map(|_| DiskChange::Deleted))
            }
            Err(error) => Err(EditError::Io {
                file: d.file.clone(),
                error,
            }),
        }
    }

    /// Every open document whose file changed on disk.
    pub fn disk_changes(&self) -> Result<Vec<(DocId, DiskChange)>, EditError> {
        let mut out = Vec::new();
        for doc in self.docs.keys() {
            if let Some(change) = self.disk_change(*doc)? {
                out.push((*doc, change));
            }
        }
        Ok(out)
    }

    /// Replaces a document's content with its file's, as one undoable transaction of the
    /// difference (`Reload <file name>`): unsaved edits are discarded, but undo brings them
    /// back (and leaves the document dirty, as it then differs from the file). The file must
    /// pass the document's kind; otherwise nothing changes. Afterwards the document is clean.
    pub fn reload(&mut self, doc: DocId) -> Result<(), EditError> {
        let d = self.doc(doc)?;
        let file = d.file.clone();
        let text = std::fs::read_to_string(&file).map_err(|error| EditError::Io {
            file: file.clone(),
            error,
        })?;
        let (root, upgraded) = upgrade(&*d.kind, parse(&file, &text)?, &file)?;
        let ops = diff(&d.root, &root);
        let was_dirty = d.dirty();
        if ops.is_empty() {
            let d = self.docs.get_mut(&doc).expect("checked above");
            d.saved = (!upgraded).then(|| d.state());
            d.disk = Some(blake3::hash(text.as_bytes()));
            self.merge_open = false;
            if was_dirty != upgraded {
                self.events.push(Event::DirtyChanged {
                    doc,
                    dirty: upgraded,
                });
            }
            return Ok(());
        }
        let label = format!("Reload {}", file_name(&file));
        self.run(&label, None, Some(doc), |tx| {
            ops.into_iter().try_for_each(|op| tx.apply(doc, op))
        })?;
        let d = self.docs.get_mut(&doc).expect("open");
        d.disk = Some(blake3::hash(text.as_bytes()));
        if upgraded {
            d.saved = None;
            self.events.push(Event::DirtyChanged { doc, dirty: true });
        }
        Ok(())
    }
}

/// A document read from `file`, brought up from an older schema version by its kind; true
/// when it was (it then differs from the file until saved).
fn upgrade(
    kind: &dyn DocumentKind,
    root: Node,
    file: &FilePath,
) -> Result<(Node, bool), EditError> {
    match kind.upgrade(&root) {
        Ok(Some(upgraded)) => Ok((upgraded, true)),
        Ok(None) => Ok((root, false)),
        Err(message) => Err(EditError::Invalid {
            doc: None,
            file: file.to_path_buf(),
            message,
        }),
    }
}

pub(crate) fn parse(file: &FilePath, text: &str) -> Result<Node, EditError> {
    Node::parse(text).map_err(|e| EditError::Parse {
        file: file.to_path_buf(),
        message: e.0,
    })
}

pub(crate) fn file_name(file: &FilePath) -> String {
    file.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.display().to_string())
}

/// Undoes `applied` (in reverse).
fn rollback(docs: &mut BTreeMap<DocId, Document>, applied: &[Applied]) {
    for a in applied.iter().rev() {
        let root = &mut docs
            .get_mut(&a.doc)
            .expect("touched documents are open")
            .root;
        a.inverse
            .apply(root)
            .expect("an op's inverse applies right after it");
    }
}

/// The path made absolute (not canonicalized: the file may not exist yet).
pub(crate) fn absolute(file: &FilePath) -> PathBuf {
    std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf())
}

pub(crate) fn write_atomically(file: &FilePath, text: &str) -> Result<(), EditError> {
    let io = |error| EditError::Io {
        file: file.to_path_buf(),
        error,
    };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let mut temp = file.as_os_str().to_owned();
    temp.push(".saving");
    let temp = PathBuf::from(temp);
    std::fs::write(&temp, text).map_err(io)?;
    std::fs::rename(&temp, file).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        io(e)
    })
}

/// The edits of one transaction. Reads see the edits made so far.
pub struct Transaction<'a> {
    docs: &'a mut BTreeMap<DocId, Document>,
    selection: &'a mut Vec<Item>,
    applied: Vec<Applied>,
}

impl fmt::Debug for Transaction<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transaction")
            .field("ops", &self.applied.len())
            .finish_non_exhaustive()
    }
}

impl Transaction<'_> {
    fn document(&self, doc: DocId) -> Result<&Document, EditError> {
        self.docs.get(&doc).ok_or(EditError::UnknownDocument(doc))
    }

    pub fn root(&self, doc: DocId) -> Result<&Node, EditError> {
        Ok(&self.document(doc)?.root)
    }

    /// The node at `path` (`None` if there is none).
    pub fn get(
        &self,
        doc: DocId,
        path: &(impl AsPath + ?Sized),
    ) -> Result<Option<&Node>, EditError> {
        Ok(self.document(doc)?.root.get(&path.as_path()?))
    }

    /// Applies an op.
    pub fn apply(&mut self, doc: DocId, op: Op) -> Result<(), EditError> {
        let d = self
            .docs
            .get_mut(&doc)
            .ok_or(EditError::UnknownDocument(doc))?;
        let inverse = op
            .apply(&mut d.root)
            .map_err(|error| EditError::Op { doc, error })?;
        selection::rebase(self.selection, doc, &op, &inverse, &d.root);
        self.applied.push(Applied {
            doc,
            forward: op,
            inverse,
        });
        Ok(())
    }

    /// Replaces the node at `path` (which must exist).
    pub fn replace(
        &mut self,
        doc: DocId,
        path: &(impl AsPath + ?Sized),
        value: impl Into<Node>,
    ) -> Result<(), EditError> {
        let path = path.as_path()?;
        self.apply(
            doc,
            Op::Replace {
                path,
                value: value.into(),
            },
        )
    }

    /// Inserts a field (at the end of its object) or an array element.
    pub fn insert(
        &mut self,
        doc: DocId,
        path: &(impl AsPath + ?Sized),
        value: impl Into<Node>,
    ) -> Result<(), EditError> {
        let path = path.as_path()?;
        self.apply(
            doc,
            Op::Insert {
                path,
                value: value.into(),
                at: None,
            },
        )
    }

    pub fn remove(&mut self, doc: DocId, path: &(impl AsPath + ?Sized)) -> Result<(), EditError> {
        let path = path.as_path()?;
        self.apply(doc, Op::Remove { path })
    }

    /// Replaces the node at `path`, or inserts it if it is missing (an optional field).
    /// Setting a value equal to the current one does nothing.
    pub fn set(
        &mut self,
        doc: DocId,
        path: &(impl AsPath + ?Sized),
        value: impl Into<Node>,
    ) -> Result<(), EditError> {
        let path = path.as_path()?;
        let value = value.into();
        match self.document(doc)?.root.get(&path) {
            Some(current) if *current == value => Ok(()),
            Some(_) => self.apply(doc, Op::Replace { path, value }),
            None => self.apply(
                doc,
                Op::Insert {
                    path,
                    value,
                    at: None,
                },
            ),
        }
    }

    /// The selection as the transaction has it so far.
    pub fn selection(&self) -> &[Item] {
        self.selection
    }

    /// Replaces the selection. Every item must name an existing node; a repeated item keeps
    /// its last place (the last item is the primary one).
    pub fn select(&mut self, items: impl IntoIterator<Item = Item>) -> Result<(), EditError> {
        let mut out: Vec<Item> = Vec::new();
        for item in items {
            self.check_item(&item)?;
            out.retain(|i| *i != item);
            out.push(item);
        }
        *self.selection = out;
        Ok(())
    }

    /// Adds an item to the selection as its primary one (moving it there if it was already
    /// selected).
    pub fn add_to_selection(&mut self, item: Item) -> Result<(), EditError> {
        self.check_item(&item)?;
        self.selection.retain(|i| *i != item);
        self.selection.push(item);
        Ok(())
    }

    /// Takes an item out of the selection (nothing if it was not selected).
    pub fn deselect(&mut self, item: &Item) {
        self.selection.retain(|i| i != item);
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
    }

    fn check_item(&self, item: &Item) -> Result<(), EditError> {
        if self.document(item.doc)?.root.get(&item.path).is_none() {
            return Err(EditError::NotFound {
                doc: item.doc,
                path: item.path.clone(),
            });
        }
        Ok(())
    }
}
