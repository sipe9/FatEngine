//! Structural diff: the ops that turn one document tree into another. Reloading a file changed
//! on disk and recovering an autosave apply a diff as an ordinary transaction, so both are
//! undoable, the UI sees only what changed, and selections in the untouched parts survive.

use crate::node::{Node, Object};
use crate::op::Op;
use crate::path::Path;

/// Ops that, applied to `from` in order, give a tree equal to `to` (field order included).
/// Unchanged subtrees produce no ops; changed objects and arrays are edited in place where
/// they can be (an object whose shared fields changed order is replaced whole).
pub fn diff(from: &Node, to: &Node) -> Vec<Op> {
    let mut ops = Vec::new();
    diff_at(&Path::root(), from, to, &mut ops);
    ops
}

fn diff_at(path: &Path, from: &Node, to: &Node, ops: &mut Vec<Op>) {
    if from == to {
        return;
    }
    match (from, to) {
        (Node::Object(a), Node::Object(b)) if same_shared_order(a, b) => {
            diff_objects(path, a, b, ops)
        }
        (Node::Array(a), Node::Array(b)) => diff_arrays(path, a, b, ops),
        _ => ops.push(Op::Replace {
            path: path.clone(),
            value: to.clone(),
        }),
    }
}

/// The fields both objects have come in the same order in each.
fn same_shared_order(a: &Object, b: &Object) -> bool {
    let in_a = a.keys().filter(|k| b.position(k).is_some());
    let in_b = b.keys().filter(|k| a.position(k).is_some());
    in_a.eq(in_b)
}

fn diff_objects(path: &Path, a: &Object, b: &Object, ops: &mut Vec<Op>) {
    for key in a.keys().filter(|k| b.position(k).is_none()) {
        ops.push(Op::Remove {
            path: path.child(key),
        });
    }
    // What is left of `a` is the shared fields in `b`'s order: walking `b` and inserting the
    // new fields at their index rebuilds `b`'s order.
    for (index, (key, value)) in b.iter().enumerate() {
        match a.get(key) {
            Some(old) => diff_at(&path.child(key), old, value, ops),
            None => ops.push(Op::Insert {
                path: path.child(key),
                value: value.clone(),
                at: Some(index),
            }),
        }
    }
}

fn diff_arrays(path: &Path, a: &[Node], b: &[Node], ops: &mut Vec<Op>) {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let old = &a[prefix..a.len() - suffix];
    let new = &b[prefix..b.len() - suffix];
    // Elements paired by position are edited in place (indices stay put), then the surplus
    // is removed or the rest inserted after them.
    let paired = old.len().min(new.len());
    for i in 0..paired {
        diff_at(&path.child((prefix + i).to_string()), &old[i], &new[i], ops);
    }
    let at = prefix + paired;
    for _ in paired..old.len() {
        ops.push(Op::Remove {
            path: path.child(at.to_string()),
        });
    }
    for (i, value) in new[paired..].iter().enumerate() {
        ops.push(Op::Insert {
            path: path.child((at + i).to_string()),
            value: value.clone(),
            at: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(text: &str) -> Node {
        Node::parse(text).expect("parse")
    }

    fn check(from: &Node, to: &Node) -> Vec<Op> {
        let ops = diff(from, to);
        let mut edited = from.clone();
        for op in &ops {
            op.apply(&mut edited)
                .unwrap_or_else(|e| panic!("{op:?} of {ops:?}: {e}"));
        }
        assert_eq!(&edited, to, "{ops:?}");
        ops
    }

    #[test]
    fn diffs_touch_only_what_changed() {
        let a = n(r#"{"a": 1, "b": {"c": [1, 2, 3], "d": "x"}, "e": true}"#);
        assert!(check(&a, &a).is_empty());
        let ops = check(
            &a,
            &n(r#"{"a": 1, "b": {"c": [1, 5, 3], "d": "x"}, "e": true}"#),
        );
        assert_eq!(
            ops,
            [Op::Replace {
                path: Path::parse("/b/c/1").unwrap(),
                value: 5u32.into()
            }]
        );
        // A new field lands at its position; a removed one goes.
        let ops = check(
            &a,
            &n(r#"{"a": 1, "z": 0, "b": {"c": [1, 2, 3], "d": "x"}}"#),
        );
        assert_eq!(ops.len(), 2, "{ops:?}");
        // Arrays: inserts and removes in the middle keep the common ends.
        let ops = check(&n("[1, 2, 3, 4]"), &n("[1, 9, 9, 3, 4]"));
        assert_eq!(ops.len(), 2, "{ops:?}");
        let ops = check(&n("[1, 2, 3, 4]"), &n("[1, 4]"));
        assert_eq!(ops.len(), 2, "{ops:?}");
        // Shared fields reordered: the object is replaced whole.
        let ops = check(&n(r#"{"a": 1, "b": 2}"#), &n(r#"{"b": 2, "a": 1}"#));
        assert_eq!(ops.len(), 1, "{ops:?}");
        check(&n("[1]"), &n(r#"{"a": 1}"#));
        check(&n("[]"), &n("[[1], [2]]"));
        check(&n("[[1], [2], 3]"), &n("[]"));
    }

    /// Random trees and random mutations of them: the diff always rebuilds the target.
    #[test]
    fn random_diffs_rebuild_the_target() {
        struct Rng(u64);
        impl Rng {
            fn below(&mut self, n: usize) -> usize {
                self.0 = self
                    .0
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((self.0 >> 33) % n as u64) as usize
            }
        }
        fn tree(rng: &mut Rng, depth: u32) -> Node {
            match rng.below(if depth == 0 { 3 } else { 6 }) {
                0 => Node::Null,
                1 => Node::from(rng.below(4) as u32),
                2 => Node::from(["a", "b", "c"][rng.below(3)]),
                3 | 4 => Node::Array((0..rng.below(4)).map(|_| tree(rng, depth - 1)).collect()),
                _ => {
                    let mut o = Object::new();
                    for _ in 0..rng.below(5) {
                        let key = ["p", "q", "r", "s", "t"][rng.below(5)];
                        o.set(key, tree(rng, depth - 1));
                    }
                    Node::Object(o)
                }
            }
        }
        /// `node` with a few random changes deep inside.
        fn mutate(rng: &mut Rng, node: &Node) -> Node {
            match node {
                Node::Array(items) if rng.below(4) != 0 => {
                    let mut items: Vec<Node> = items.iter().map(|i| mutate(rng, i)).collect();
                    match rng.below(4) {
                        0 if !items.is_empty() => {
                            items.remove(rng.below(items.len()));
                        }
                        1 => items.insert(rng.below(items.len() + 1), tree(rng, 2)),
                        _ => {}
                    }
                    Node::Array(items)
                }
                Node::Object(o) if rng.below(4) != 0 => {
                    let mut out = Object::new();
                    for (k, v) in o.iter() {
                        if rng.below(6) != 0 {
                            out.set(k, mutate(rng, v));
                        }
                    }
                    if rng.below(3) == 0 {
                        let key = ["p", "q", "r", "s", "t", "u"][rng.below(6)];
                        if out.position(key).is_none() {
                            out.insert_at(rng.below(out.len() + 1), key, tree(rng, 2));
                        }
                    }
                    Node::Object(out)
                }
                _ if rng.below(5) == 0 => tree(rng, 2),
                other => other.clone(),
            }
        }
        let mut rng = Rng(0x5eed);
        for _ in 0..3000 {
            let from = tree(&mut rng, 4);
            let to = if rng.below(4) == 0 {
                tree(&mut rng, 4)
            } else {
                mutate(&mut rng, &from)
            };
            check(&from, &to);
        }
    }
}
