//! Edits: the three primitive changes to a document tree. Applying one returns its inverse, so
//! undo needs no per-command code, and the applied ops are the change diffs the UI receives.
//! Ops serialize as JSON (`{"op": "replace", "path": "/a/0", "value": 1}`), close to JSON
//! Patch (RFC 6902), for IPC, scripts and session recordings.

use std::fmt;

use fe_reflect::Reflect;
use serde::{Deserialize, Serialize};

use crate::node::{Node, index_token};
use crate::path::Path;

/// One change to a document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Replaces the node at `path`, which must exist (the root included).
    Replace { path: Path, value: Node },
    /// Adds a field to an object (its name the last token, which must not be present), or an
    /// element to an array (at the last token's index, at most the length; `-` appends). A
    /// field goes at position `at` (default: the end).
    Insert {
        path: Path,
        value: Node,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<usize>,
    },
    /// Removes the field or element at `path` (not the root).
    Remove { path: Path },
}

/// An op that does not fit the document (nothing was changed).
#[derive(Debug, Clone, PartialEq)]
pub struct OpError {
    pub path: Path,
    pub message: String,
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = if self.path.is_root() {
            "the root".to_owned()
        } else {
            format!("'{}'", self.path)
        };
        write!(f, "at {path}: {}", self.message)
    }
}

impl std::error::Error for OpError {}

impl Op {
    pub fn path(&self) -> &Path {
        match self {
            Op::Replace { path, .. } | Op::Insert { path, .. } | Op::Remove { path } => path,
        }
    }

    /// Applies the op to `root`, returning the op that undoes it. On error `root` is
    /// unchanged.
    pub fn apply(&self, root: &mut Node) -> Result<Op, OpError> {
        match self {
            Op::Replace { path, value } => {
                let slot = root
                    .get_mut(path)
                    .ok_or_else(|| error(path, "nothing to replace"))?;
                let old = std::mem::replace(slot, value.clone());
                Ok(Op::Replace {
                    path: path.clone(),
                    value: old,
                })
            }
            Op::Insert { path, value, at } => {
                let (parent_path, token) = path
                    .split_last()
                    .ok_or_else(|| error(path, "the root cannot be inserted"))?;
                let parent = root
                    .get_mut(&parent_path)
                    .ok_or_else(|| error(path, "no container to insert into"))?;
                match parent {
                    Node::Object(object) => {
                        if object.position(token).is_some() {
                            return Err(error(path, "the field is already present"));
                        }
                        let index = at.unwrap_or(object.len());
                        if !object.insert_at(index, token, value.clone()) {
                            return Err(error(
                                path,
                                format!(
                                    "position {index} is past the end ({} fields)",
                                    object.len()
                                ),
                            ));
                        }
                        Ok(Op::Remove { path: path.clone() })
                    }
                    Node::Array(array) => {
                        if at.is_some() {
                            return Err(error(path, "'at' is for object fields"));
                        }
                        let index = if token == "-" {
                            array.len()
                        } else {
                            index_token(token).ok_or_else(|| error(path, "not an array index"))?
                        };
                        if index > array.len() {
                            return Err(error(
                                path,
                                format!("index {index} is past the end ({} elements)", array.len()),
                            ));
                        }
                        array.insert(index, value.clone());
                        Ok(Op::Remove {
                            path: parent_path.child(index.to_string()),
                        })
                    }
                    other => Err(error(
                        path,
                        format!("cannot insert into {}", other.type_name()),
                    )),
                }
            }
            Op::Remove { path } => {
                let (parent_path, token) = path
                    .split_last()
                    .ok_or_else(|| error(path, "the root cannot be removed"))?;
                let parent = root
                    .get_mut(&parent_path)
                    .ok_or_else(|| error(path, "nothing to remove"))?;
                match parent {
                    Node::Object(object) => {
                        let (index, old) = object
                            .remove(token)
                            .ok_or_else(|| error(path, "nothing to remove"))?;
                        Ok(Op::Insert {
                            path: path.clone(),
                            value: old,
                            at: Some(index),
                        })
                    }
                    Node::Array(array) => {
                        let index = index_token(token)
                            .filter(|i| *i < array.len())
                            .ok_or_else(|| error(path, "nothing to remove"))?;
                        let old = array.remove(index);
                        Ok(Op::Insert {
                            path: path.clone(),
                            value: old,
                            at: None,
                        })
                    }
                    _ => Err(error(path, "nothing to remove")),
                }
            }
        }
    }
}

fn error(path: &Path, message: impl Into<String>) -> OpError {
    OpError {
        path: path.clone(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> Path {
        Path::parse(text).expect("path")
    }

    fn doc() -> Node {
        Node::parse(
            r#"{"format": "fe.map", "settings": {"clear_color": [0.1, 0.2, 0.3], "scenes": [{"name": "a"}, {"name": "b"}]}, "notes": "x"}"#,
        )
        .expect("parse")
    }

    /// Applies `op`, checks the result with `check`, then the inverse restores the document
    /// exactly (field order included), and re-applying the inverse's inverse gives the same
    /// edited document again.
    fn round_trip(op: Op, check: impl Fn(&Node)) {
        let original = doc();
        let mut edited = original.clone();
        let inverse = op.apply(&mut edited).expect("apply");
        check(&edited);
        let mut restored = edited.clone();
        let redo = inverse.apply(&mut restored).expect("undo");
        assert_eq!(restored, original, "undo of {op:?}");
        let mut again = restored;
        redo.apply(&mut again).expect("redo");
        assert_eq!(again, edited, "redo of {op:?}");
    }

    #[test]
    fn every_op_is_undone_exactly() {
        round_trip(
            Op::Replace {
                path: p("/settings/clear_color/1"),
                value: 0.9.into(),
            },
            |d| assert_eq!(d.get(&p("/settings/clear_color/1")), Some(&Node::from(0.9))),
        );
        round_trip(
            Op::Replace {
                path: p(""),
                value: Node::object(),
            },
            |d| assert_eq!(d, &Node::object()),
        );
        round_trip(
            Op::Insert {
                path: p("/settings/lighting"),
                value: Node::object(),
                at: Some(1),
            },
            |d| {
                let keys: Vec<_> = d
                    .get(&p("/settings"))
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .keys()
                    .collect();
                assert_eq!(keys, ["clear_color", "lighting", "scenes"]);
            },
        );
        round_trip(
            Op::Insert {
                path: p("/settings/scenes/1"),
                value: "mid".into(),
                at: None,
            },
            |d| {
                assert_eq!(
                    d.get(&p("/settings/scenes/1")).and_then(Node::as_str),
                    Some("mid")
                )
            },
        );
        round_trip(
            Op::Insert {
                path: p("/settings/scenes/-"),
                value: "end".into(),
                at: None,
            },
            |d| {
                assert_eq!(
                    d.get(&p("/settings/scenes/2")).and_then(Node::as_str),
                    Some("end")
                )
            },
        );
        // Removing a middle field must put it back in the middle.
        round_trip(
            Op::Remove {
                path: p("/settings"),
            },
            |d| {
                assert_eq!(
                    d.as_object().unwrap().keys().collect::<Vec<_>>(),
                    ["format", "notes"]
                );
            },
        );
        round_trip(
            Op::Remove {
                path: p("/settings/scenes/0"),
            },
            |d| {
                assert_eq!(
                    d.get(&p("/settings/scenes/0/name")).and_then(Node::as_str),
                    Some("b")
                )
            },
        );
    }

    #[test]
    fn ops_that_do_not_fit_change_nothing() {
        let cases = [
            Op::Replace {
                path: p("/missing"),
                value: Node::Null,
            },
            Op::Insert {
                path: p("/notes"),
                value: Node::Null,
                at: None,
            },
            Op::Insert {
                path: p("/new"),
                value: Node::Null,
                at: Some(9),
            },
            Op::Insert {
                path: p("/settings/scenes/5"),
                value: Node::Null,
                at: None,
            },
            Op::Insert {
                path: p("/settings/scenes/01"),
                value: Node::Null,
                at: None,
            },
            Op::Insert {
                path: p("/notes/x"),
                value: Node::Null,
                at: None,
            },
            Op::Insert {
                path: p(""),
                value: Node::Null,
                at: None,
            },
            Op::Remove { path: p("") },
            Op::Remove {
                path: p("/settings/scenes/2"),
            },
            Op::Remove {
                path: p("/settings/nothing"),
            },
        ];
        for op in cases {
            let mut d = doc();
            let e = op.apply(&mut d).expect_err(&format!("{op:?}"));
            assert_eq!(d, doc(), "{op:?} changed the document");
            assert!(!e.to_string().is_empty());
        }
    }

    #[test]
    fn ops_serialize_like_json_patch() {
        let op = Op::Insert {
            path: p("/settings/scenes/-"),
            value: Node::from(1u32),
            at: None,
        };
        let text = serde_json::to_string(&op).expect("json");
        assert_eq!(
            text,
            r#"{"op":"insert","path":"/settings/scenes/-","value":1}"#
        );
        assert_eq!(serde_json::from_str::<Op>(&text).expect("parse"), op);
        let remove: Op = serde_json::from_str(r#"{"op":"remove","path":"/a"}"#).expect("parse");
        assert_eq!(remove, Op::Remove { path: p("/a") });
    }
}
