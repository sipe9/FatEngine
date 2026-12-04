//! The built-in commands: generic edits of any document by path. Arguments are JSON objects;
//! `doc` is a document id, `path` a JSON Pointer.
//!
//! | Command | Arguments | Result |
//! |---|---|---|
//! | `doc.set` | `doc`, `path`, `value` | null |
//! | `doc.set_many` | `edits` (a list of `{doc, path, value}`) | null |
//! | `doc.insert` | `doc`, `path`, `value` | null |
//! | `doc.remove` | `doc`, `path` | the removed value |
//! | `doc.apply` | `doc`, `ops` (a list of [`Op`]s) | null |
//! | `selection.set` | `items` (a list of `{doc, path}`) | the selection |
//! | `selection.add` | `doc`, `path` | the selection |
//! | `selection.remove` | `doc`, `path` | the selection |
//! | `selection.clear` | none | the selection |
//!
//! The selection commands change no document, so they leave no undo entry.

use std::sync::Arc;

use crate::error::EditError;
use crate::model::{CommandInfo, DocId, EditorModel};
use crate::node::Node;
use crate::op::Op;
use crate::path::Path;
use crate::selection::Item;

pub(crate) fn register(model: &mut EditorModel) {
    let info = |name: &str, label: &str, description: &str, arguments: &str| CommandInfo {
        name: name.to_owned(),
        label: label.to_owned(),
        description: description.to_owned(),
        arguments: arguments.to_owned(),
    };
    model.register_command(
        info(
            "doc.set",
            "Set Value",
            "Sets the value at a path: replaces it, or adds a missing object field.",
            "doc: document id; path: JSON Pointer; value: any JSON",
        ),
        Arc::new(|tx, args| {
            let a = Arguments::new("doc.set", args)?;
            tx.set(a.doc()?, &a.path("path")?, a.value("value")?.clone())?;
            Ok(Node::Null)
        }),
    );
    model.register_command(
        info(
            "doc.set_many",
            "Set Values",
            "Sets several values, in any open documents, as one step (editing several objects \
             at once).",
            "edits: [{doc: document id, path: JSON Pointer, value: any JSON}]",
        ),
        Arc::new(|tx, args| {
            let a = Arguments::new("doc.set_many", args)?;
            let edits = a
                .value("edits")?
                .as_array()
                .ok_or_else(|| a.bad("'edits' must be a list of {doc, path, value}"))?;
            for (i, e) in edits.iter().enumerate() {
                let e = Arguments::new("doc.set_many", e)
                    .map_err(|_| a.bad(format!("edits[{i}] must be an object")))?;
                tx.set(e.doc()?, &e.path("path")?, e.value("value")?.clone())?;
            }
            Ok(Node::Null)
        }),
    );
    model.register_command(
        info(
            "doc.insert",
            "Insert Value",
            "Inserts an object field or an array element (index '-' appends).",
            "doc: document id; path: JSON Pointer; value: any JSON",
        ),
        Arc::new(|tx, args| {
            let a = Arguments::new("doc.insert", args)?;
            tx.insert(a.doc()?, &a.path("path")?, a.value("value")?.clone())?;
            Ok(Node::Null)
        }),
    );
    model.register_command(
        info(
            "doc.remove",
            "Remove Value",
            "Removes an object field or an array element; returns it.",
            "doc: document id; path: JSON Pointer",
        ),
        Arc::new(|tx, args| {
            let a = Arguments::new("doc.remove", args)?;
            let (doc, path) = (a.doc()?, a.path("path")?);
            let old = tx.get(doc, &path)?.cloned().unwrap_or_default();
            tx.remove(doc, &path)?;
            Ok(old)
        }),
    );
    model.register_command(
        info(
            "doc.apply",
            "Edit",
            "Applies a list of ops (replace, insert, remove) as one step.",
            "doc: document id; ops: [{op: replace|insert|remove, path, value?, at?}]",
        ),
        Arc::new(|tx, args| {
            let a = Arguments::new("doc.apply", args)?;
            let doc = a.doc()?;
            let ops: Vec<Op> = a
                .value("ops")?
                .to_typed()
                .map_err(|e| a.bad(format!("ops: {e}")))?;
            for op in ops {
                tx.apply(doc, op)?;
            }
            Ok(Node::Null)
        }),
    );
    let selection = |tx: &crate::model::Transaction<'_>| {
        Node::from_serialize(tx.selection()).expect("a selection serializes")
    };
    model.register_command(
        info(
            "selection.set",
            "Select",
            "Replaces the selection; the last item is the primary one. Returns the selection.",
            "items: [{doc: document id, path: JSON Pointer}]",
        ),
        Arc::new(move |tx, args| {
            let a = Arguments::new("selection.set", args)?;
            let items: Vec<Item> = a
                .value("items")?
                .to_typed()
                .map_err(|e| a.bad(format!("items: {e}")))?;
            tx.select(items)?;
            Ok(selection(tx))
        }),
    );
    model.register_command(
        info(
            "selection.add",
            "Select",
            "Adds a node to the selection as the primary one. Returns the selection.",
            "doc: document id; path: JSON Pointer",
        ),
        Arc::new(move |tx, args| {
            let a = Arguments::new("selection.add", args)?;
            tx.add_to_selection(Item::new(a.doc()?, a.path("path")?))?;
            Ok(selection(tx))
        }),
    );
    model.register_command(
        info(
            "selection.remove",
            "Deselect",
            "Takes a node out of the selection. Returns the selection.",
            "doc: document id; path: JSON Pointer",
        ),
        Arc::new(move |tx, args| {
            let a = Arguments::new("selection.remove", args)?;
            tx.deselect(&Item::new(a.doc()?, a.path("path")?));
            Ok(selection(tx))
        }),
    );
    model.register_command(
        info(
            "selection.clear",
            "Deselect All",
            "Empties the selection. Returns the (empty) selection.",
            "none",
        ),
        Arc::new(move |tx, _| {
            tx.clear_selection();
            Ok(selection(tx))
        }),
    );
}

/// A command's arguments object, with errors naming the command.
#[derive(Debug)]
pub struct Arguments<'a> {
    command: &'a str,
    args: &'a Node,
}

impl<'a> Arguments<'a> {
    pub fn new(command: &'a str, args: &'a Node) -> Result<Arguments<'a>, EditError> {
        let a = Arguments { command, args };
        if args.as_object().is_none() {
            return Err(a.bad(format!(
                "arguments must be an object, not {}",
                args.type_name()
            )));
        }
        Ok(a)
    }

    pub fn bad(&self, message: impl Into<String>) -> EditError {
        EditError::BadArguments {
            command: self.command.to_owned(),
            message: message.into(),
        }
    }

    /// A required argument.
    pub fn value(&self, name: &str) -> Result<&'a Node, EditError> {
        self.args
            .as_object()
            .and_then(|o| o.get(name))
            .ok_or_else(|| self.bad(format!("missing '{name}'")))
    }

    /// The `doc` argument.
    pub fn doc(&self) -> Result<DocId, EditError> {
        self.value("doc")?
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map(DocId)
            .ok_or_else(|| self.bad("'doc' must be a document id"))
    }

    /// A JSON Pointer argument.
    pub fn path(&self, name: &str) -> Result<Path, EditError> {
        let text = self
            .value(name)?
            .as_str()
            .ok_or_else(|| self.bad(format!("'{name}' must be a JSON Pointer string")))?;
        Path::parse(text).map_err(|e| self.bad(e.to_string()))
    }
}
