//! The UI's copy of the core's state, rebuilt from a snapshot and the events after it. The
//! web UI keeps one in TypeScript (`editor/ui/src/ipc/mirror.ts`); this one is the reference
//! it is tested against, and proves the events are a complete log of the model.

use std::collections::BTreeMap;

use fe_editor_model::{CommandInfo, DocId, Event, Item};

use crate::protocol::{
    DiskConflict, DocumentState, RecoveryEntry, RendererState, Reply, ServerMessage, Snapshot,
};

/// The state a UI sees.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mirror {
    pub documents: BTreeMap<DocId, DocumentState>,
    pub selection: Vec<Item>,
    pub undo: Option<String>,
    pub redo: Option<String>,
    pub commands: Vec<CommandInfo>,
    pub recovery: Vec<RecoveryEntry>,
    pub disk: Vec<DiskConflict>,
    pub renderer: RendererState,
}

fn doc_mut<'a>(
    documents: &'a mut BTreeMap<DocId, DocumentState>,
    doc: &DocId,
) -> Result<&'a mut DocumentState, String> {
    documents
        .get_mut(doc)
        .ok_or_else(|| format!("{doc} is not open in the mirror"))
}

impl Mirror {
    pub fn from_snapshot(snapshot: Snapshot) -> Mirror {
        Mirror {
            documents: snapshot.documents.into_iter().map(|d| (d.doc, d)).collect(),
            selection: snapshot.selection,
            undo: snapshot.undo,
            redo: snapshot.redo,
            commands: snapshot.commands,
            recovery: snapshot.recovery,
            disk: snapshot.disk,
            renderer: snapshot.renderer,
        }
    }

    /// The mirrored state as a snapshot (documents by id).
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            documents: self.documents.values().cloned().collect(),
            selection: self.selection.clone(),
            undo: self.undo.clone(),
            redo: self.redo.clone(),
            commands: self.commands.clone(),
            recovery: self.recovery.clone(),
            disk: self.disk.clone(),
            renderer: self.renderer.clone(),
        }
    }

    /// Takes in a message: events change the state, a snapshot replaces it, other replies and
    /// errors change nothing.
    pub fn receive(&mut self, message: &ServerMessage) -> Result<(), String> {
        match message {
            ServerMessage::Events { events } => events.iter().try_for_each(|e| self.apply(e)),
            ServerMessage::Reply {
                reply: Reply::Welcome { snapshot, .. } | Reply::Snapshot { snapshot },
                ..
            } => {
                *self = Mirror::from_snapshot(snapshot.clone());
                Ok(())
            }
            ServerMessage::Recovery { recoverable } => {
                self.recovery = recoverable.clone();
                Ok(())
            }
            ServerMessage::Disk { changes } => {
                self.disk = changes.clone();
                Ok(())
            }
            ServerMessage::Renderer { renderer } => {
                self.renderer = renderer.clone();
                Ok(())
            }
            ServerMessage::Reply { .. }
            | ServerMessage::Error { .. }
            | ServerMessage::Notice { .. }
            | ServerMessage::FilesChanged
            | ServerMessage::Picked { .. }
            | ServerMessage::ViewportStats { .. }
            | ServerMessage::MaterialPreviews { .. }
            | ServerMessage::ViewportGizmo { .. }
            | ServerMessage::ConfirmClose { .. } => Ok(()),
        }
    }

    /// Applies one event. An event that does not fit (an unknown document, an op that does
    /// not apply) means the mirror and the core have parted: an error.
    pub fn apply(&mut self, event: &Event) -> Result<(), String> {
        match event {
            Event::Opened { doc, file, root } => {
                let state = DocumentState {
                    doc: *doc,
                    file: file.clone(),
                    dirty: false,
                    root: root.clone(),
                };
                if self.documents.insert(*doc, state).is_some() {
                    return Err(format!("{doc} opened twice"));
                }
            }
            Event::Closed { doc } => {
                self.documents
                    .remove(doc)
                    .ok_or_else(|| format!("{doc} closed but not open"))?;
            }
            Event::Moved { doc, file } => doc_mut(&mut self.documents, doc)?.file = file.clone(),
            Event::Changed { doc, ops } => {
                let d = doc_mut(&mut self.documents, doc)?;
                for op in ops {
                    op.apply(&mut d.root).map_err(|e| format!("{doc}: {e}"))?;
                }
            }
            Event::Saved { doc } => {
                doc_mut(&mut self.documents, doc)?;
            }
            Event::DirtyChanged { doc, dirty } => doc_mut(&mut self.documents, doc)?.dirty = *dirty,
            Event::HistoryChanged { undo, redo } => {
                self.undo = undo.clone();
                self.redo = redo.clone();
            }
            Event::SelectionChanged { selection } => self.selection = selection.clone(),
        }
        Ok(())
    }
}
