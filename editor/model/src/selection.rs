//! Selection: what the user is working on, as nodes in documents (an entity in a map, a
//! material's layer). One selection for the model, ordered, the last item being the primary
//! one (the inspector's focus, the gizmo's pivot).
//!
//! - **Not its own undo step, but restored by undo:** changing the selection alone leaves no
//!   history entry, but every entry remembers the selection before and after it, so undoing
//!   a delete selects the restored thing again and redo selects what the edit left selected.
//! - **Kept valid by edits:** ops move selected paths with them (an array insert before a
//!   selected element shifts its index) and drop the ones they remove. A transaction can
//!   change documents and the selection together (duplicate, then select the copies), all or
//!   nothing.

use fe_reflect::Reflect;
use serde::{Deserialize, Serialize};

use crate::model::DocId;
use crate::node::{Node, index_token};
use crate::op::Op;
use crate::path::Path;

/// A selected node.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Reflect)]
pub struct Item {
    pub doc: DocId,
    pub path: Path,
}

impl Item {
    pub fn new(doc: DocId, path: Path) -> Item {
        Item { doc, path }
    }
}

/// Moves the selected paths of `doc` past `op`, just applied to `root` (`inverse` is what
/// applying it returned), and drops the ones it removed or replaced away.
pub(crate) fn rebase(items: &mut Vec<Item>, doc: DocId, op: &Op, inverse: &Op, root: &Node) {
    match op {
        // Below a replaced node, what is still there stays selected.
        Op::Replace { .. } => items.retain(|i| i.doc != doc || root.get(&i.path).is_some()),
        Op::Insert { .. } => {
            // The inverse of an array insert removes the concrete index (`-` resolved).
            let Op::Remove { path } = inverse else {
                return;
            };
            if let Some((parent, index)) = array_slot(path, root) {
                shift(items, doc, &parent, |j| (j >= index).then_some(j + 1));
            }
        }
        Op::Remove { path } => {
            items.retain(|i| i.doc != doc || !i.path.starts_with(path));
            if let Some((parent, index)) = array_slot(path, root) {
                shift(items, doc, &parent, |j| (j > index).then(|| j - 1));
            }
        }
    }
}

/// The array and index `path` names, if its parent in `root` is an array.
fn array_slot(path: &Path, root: &Node) -> Option<(Path, usize)> {
    let (parent, token) = path.split_last()?;
    let index = index_token(token)?;
    matches!(root.get(&parent), Some(Node::Array(_))).then_some((parent, index))
}

/// Renumbers the paths of `doc` below the array at `parent` by `map` (`None`: unchanged).
fn shift(items: &mut [Item], doc: DocId, parent: &Path, map: impl Fn(usize) -> Option<usize>) {
    let depth = parent.tokens().len();
    for item in items.iter_mut() {
        if item.doc != doc || item.path.tokens().len() <= depth || !item.path.starts_with(parent) {
            continue;
        }
        let Some(new) = index_token(&item.path.tokens()[depth]).and_then(&map) else {
            continue;
        };
        let mut tokens = item.path.tokens().to_vec();
        tokens[depth] = new.to_string();
        item.path = Path::from_tokens(tokens);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> Path {
        Path::parse(text).expect("path")
    }

    /// Applies `op` to the document and rebases a selection of `paths` past it.
    fn after(op: Op, paths: &[&str]) -> Vec<String> {
        let mut root = Node::parse(
            r#"{"list": [{"n": 0}, {"n": 1}, {"n": 2}, {"n": 3}], "obj": {"0": "a", "1": "b"}}"#,
        )
        .expect("parse");
        let doc = DocId(1);
        let mut items: Vec<Item> = paths.iter().map(|s| Item::new(doc, p(s))).collect();
        items.push(Item::new(DocId(2), p("/list/0")));
        let inverse = op.apply(&mut root).expect("apply");
        rebase(&mut items, doc, &op, &inverse, &root);
        assert_eq!(
            items.pop(),
            Some(Item::new(DocId(2), p("/list/0"))),
            "other documents are untouched"
        );
        items.iter().map(|i| i.path.to_string()).collect()
    }

    #[test]
    fn selected_paths_follow_the_edits() {
        let selection = ["/list/1", "/list/2/n", "/obj/1"];
        let insert = |path: &str| Op::Insert {
            path: p(path),
            value: Node::Null,
            at: None,
        };
        assert_eq!(
            after(insert("/list/1"), &selection),
            ["/list/2", "/list/3/n", "/obj/1"]
        );
        assert_eq!(after(insert("/list/-"), &selection), selection);
        assert_eq!(
            after(insert("/list/2"), &selection),
            ["/list/1", "/list/3/n", "/obj/1"]
        );
        // Object fields are named, not numbered: nothing moves.
        assert_eq!(after(insert("/obj/2"), &selection), selection);
        let remove = |path: &str| Op::Remove { path: p(path) };
        assert_eq!(
            after(remove("/list/0"), &selection),
            ["/list/0", "/list/1/n", "/obj/1"]
        );
        assert_eq!(
            after(remove("/list/1"), &selection),
            ["/list/1/n", "/obj/1"]
        );
        assert_eq!(
            after(remove("/list/2/n"), &selection),
            ["/list/1", "/obj/1"]
        );
        assert_eq!(after(remove("/obj/0"), &selection), selection);
        assert_eq!(after(remove("/list"), &selection), ["/obj/1"]);
        // A replaced node stays selected; what is gone below it does not.
        let replace = |path: &str, value: &str| Op::Replace {
            path: p(path),
            value: Node::parse(value).unwrap(),
        };
        assert_eq!(after(replace("/list/1", "{}"), &selection), selection);
        assert_eq!(
            after(replace("/list", "[0, 1]"), &selection),
            ["/list/1", "/obj/1"]
        );
    }
}
