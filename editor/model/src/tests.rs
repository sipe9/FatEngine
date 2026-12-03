//! The model's behaviour: transactions, rollback, undo/redo, merging, dirty tracking, events,
//! closing, commands, saving, and a randomized edit/undo/redo run against snapshots.

use std::sync::Arc;

use crate::{DocId, EditError, EditorModel, Event, JsonKind, Node, Op, Path};

const GUID_A: &str = "d6eaf7e1-21bb-4cc1-b6b4-7c95d4fb8be5";
const GUID_B: &str = "5c0e41a2-1f6b-4a43-9d0e-6a4f2b8c7d11";

fn thing(guid: &str) -> Node {
    Node::parse(&format!(
        r#"{{"format": "fe.thing", "schema_version": 1, "guid": "{guid}", "size": 1, "items": ["a", "b"], "nested": {{"x": 0.5}}}}"#
    ))
    .expect("parse")
}

/// A model with the `fthing` kind and two new documents (dirty: never saved).
fn model() -> (EditorModel, DocId, DocId) {
    let mut m = EditorModel::new();
    m.register_kind(Arc::new(JsonKind::new("fthing", "fe.thing")));
    let a = m.create("A.fthing", thing(GUID_A)).expect("create a");
    let b = m.create("B.fthing", thing(GUID_B)).expect("create b");
    m.drain_events();
    (m, a, b)
}

fn size(m: &EditorModel, doc: DocId) -> u64 {
    m.get(doc, "/size").unwrap().and_then(Node::as_u64).unwrap()
}

#[test]
fn a_transaction_is_one_undo_step() {
    let (mut m, a, _) = model();
    m.transact("Edit", |tx| {
        tx.set(a, "/size", 2u32)?;
        tx.insert(a, "/items/-", "c")?;
        tx.remove(a, "/nested")
    })
    .expect("edit");
    assert_eq!(size(&m, a), 2);
    assert_eq!(
        m.get(a, "/items/2").unwrap().and_then(Node::as_str),
        Some("c")
    );
    assert_eq!(m.history(), ["Edit"]);
    assert_eq!(m.undo().expect("undo").as_deref(), Some("Edit"));
    assert_eq!(m.root(a).unwrap(), &thing(GUID_A));
    assert_eq!(m.redo_label(), Some("Edit"));
    assert_eq!(m.redo().expect("redo").as_deref(), Some("Edit"));
    assert_eq!(size(&m, a), 2);
    assert!(m.get(a, "/nested").unwrap().is_none());
    assert_eq!(m.undo().unwrap().as_deref(), Some("Edit"));
    assert_eq!(m.undo().unwrap(), None);
}

#[test]
fn a_failing_transaction_changes_nothing() {
    let (mut m, a, b) = model();
    let e = m
        .transact("Edit", |tx| {
            tx.set(a, "/size", 5u32)?;
            tx.set(b, "/size", 6u32)?;
            tx.remove(a, "/missing")
        })
        .expect_err("fails");
    assert!(matches!(e, EditError::Op { doc, .. } if doc == a), "{e}");
    assert_eq!(m.root(a).unwrap(), &thing(GUID_A));
    assert_eq!(m.root(b).unwrap(), &thing(GUID_B));
    assert!(m.history().is_empty());
    assert!(m.drain_events().is_empty());

    // A command's own error rolls back too.
    let e = m
        .transact("Edit", |tx| -> Result<(), EditError> {
            tx.set(a, "/size", 5u32)?;
            Err(EditError::Failed("no".into()))
        })
        .expect_err("fails");
    assert!(matches!(e, EditError::Failed(_)));
    assert_eq!(size(&m, a), 1);
}

#[test]
fn an_edit_its_kind_rejects_is_rolled_back() {
    let (mut m, a, _) = model();
    let e = m
        .transact("Break", |tx| {
            tx.set(a, "/size", 3u32)?;
            tx.replace(a, "/format", "fe.other")
        })
        .expect_err("rejected");
    match e {
        EditError::Invalid { doc, message, .. } => {
            assert_eq!(doc, Some(a));
            assert!(message.contains("fe.other"), "{message}");
        }
        other => panic!("{other}"),
    }
    assert_eq!(m.root(a).unwrap(), &thing(GUID_A));
    assert!(m.history().is_empty());
}

#[test]
fn transactions_without_changes_leave_no_history() {
    let (mut m, a, _) = model();
    m.transact("Nothing", |tx| tx.set(a, "/size", 1u32))
        .expect("same value");
    m.transact("Read", |tx| tx.get(a, "/size").map(|_| ()))
        .expect("read");
    assert!(m.history().is_empty());
    assert!(m.drain_events().is_empty());
}

#[test]
fn drags_merge_into_one_step_until_sealed() {
    let (mut m, a, b) = model();
    for i in 2..12u32 {
        m.transact_merging("Drag", "gizmo", |tx| tx.set(a, "/size", i))
            .expect("drag");
    }
    assert_eq!(m.history(), ["Drag"]);
    // Another document joins the same drag.
    m.transact_merging("Drag", "gizmo", |tx| tx.set(b, "/size", 7u32))
        .expect("drag b");
    assert_eq!(m.history(), ["Drag"]);
    m.seal();
    m.transact_merging("Drag", "gizmo", |tx| tx.set(a, "/size", 20u32))
        .expect("drag");
    m.transact_merging("Slide", "slider", |tx| tx.set(a, "/size", 21u32))
        .expect("slide");
    assert_eq!(m.history(), ["Drag", "Drag", "Slide"]);
    m.undo().unwrap();
    m.undo().unwrap();
    assert_eq!(size(&m, a), 11);
    m.undo().unwrap();
    assert_eq!(size(&m, a), 1);
    assert_eq!(size(&m, b), 1);
    // After an undo, a merging edit starts a new entry (and clears redo).
    m.redo().unwrap();
    m.transact_merging("Drag", "gizmo", |tx| tx.set(a, "/size", 30u32))
        .expect("drag");
    assert_eq!(m.history(), ["Drag", "Drag"]);
    assert_eq!(m.redo_label(), None);
}

#[test]
fn documents_are_clean_again_at_their_saved_state() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut m, _, _) = model();
    let file = dir.path().join("C.fthing");
    let c = m.create(&file, thing(GUID_A)).expect("create");
    assert!(m.is_dirty(c).unwrap(), "new documents are dirty");
    m.save(c).expect("save");
    assert!(!m.is_dirty(c).unwrap());
    m.transact("One", |tx| tx.set(c, "/size", 2u32)).unwrap();
    assert!(m.is_dirty(c).unwrap());
    m.undo().unwrap();
    assert!(!m.is_dirty(c).unwrap(), "undone back to the saved state");
    m.redo().unwrap();
    m.save(c).expect("save");
    m.undo().unwrap();
    assert!(m.is_dirty(c).unwrap(), "undone past the saved state");
    m.redo().unwrap();
    assert!(!m.is_dirty(c).unwrap());
    // A drag in progress at save time: later steps of it are a new entry, so undoing them
    // returns to the saved state.
    m.transact_merging("Drag", "k", |tx| tx.set(c, "/size", 3u32))
        .unwrap();
    m.save(c).unwrap();
    m.transact_merging("Drag", "k", |tx| tx.set(c, "/size", 4u32))
        .unwrap();
    assert!(m.is_dirty(c).unwrap());
    m.undo().unwrap();
    assert!(!m.is_dirty(c).unwrap());
    assert_eq!(size(&m, c), 3);
}

#[test]
fn events_follow_every_change() {
    let (mut m, a, b) = model();
    m.transact("Edit", |tx| {
        tx.set(a, "/size", 2u32)?;
        tx.set(b, "/size", 3u32)?;
        tx.insert(a, "/items/-", "c")
    })
    .unwrap();
    let p = |t: &str| Path::parse(t).unwrap();
    assert_eq!(
        m.drain_events(),
        [
            Event::Changed {
                doc: a,
                ops: vec![
                    Op::Replace {
                        path: p("/size"),
                        value: 2u32.into()
                    },
                    Op::Insert {
                        path: p("/items/-"),
                        value: "c".into(),
                        at: None
                    },
                ],
            },
            Event::Changed {
                doc: b,
                ops: vec![Op::Replace {
                    path: p("/size"),
                    value: 3u32.into()
                }],
            },
            Event::HistoryChanged,
        ]
    );
    m.undo().unwrap();
    assert_eq!(
        m.drain_events(),
        [
            Event::Changed {
                doc: a,
                ops: vec![
                    Op::Remove {
                        path: p("/items/2")
                    },
                    Op::Replace {
                        path: p("/size"),
                        value: 1u32.into()
                    },
                ],
            },
            Event::Changed {
                doc: b,
                ops: vec![Op::Replace {
                    path: p("/size"),
                    value: 1u32.into()
                }],
            },
            Event::HistoryChanged,
        ]
    );
    // Events serialize for the UI.
    let text = serde_json::to_string(&Event::DirtyChanged {
        doc: a,
        dirty: true,
    })
    .unwrap();
    assert_eq!(
        text,
        format!(r#"{{"event":"dirty_changed","doc":{},"dirty":true}}"#, a.0)
    );
}

#[test]
fn closing_a_document_drops_its_history() {
    let (mut m, a, b) = model();
    m.transact("A1", |tx| tx.set(a, "/size", 2u32)).unwrap();
    m.transact("B1", |tx| tx.set(b, "/size", 2u32)).unwrap();
    m.transact("Both", |tx| {
        tx.set(a, "/size", 3u32)?;
        tx.set(b, "/size", 3u32)
    })
    .unwrap();
    m.transact("B2", |tx| tx.set(b, "/size", 4u32)).unwrap();
    m.transact("A2", |tx| tx.set(a, "/size", 4u32)).unwrap();
    m.close(a).unwrap();
    // "Both" and everything before it go ("B1" could no longer be undone in order); "A2"
    // goes with its document.
    assert_eq!(m.history(), ["B2"]);
    m.undo().unwrap();
    assert_eq!(size(&m, b), 3);
    assert!(matches!(m.root(a), Err(EditError::UnknownDocument(_))));
    assert!(m.undo().unwrap().is_none());
}

#[test]
fn new_edits_clear_redo_and_the_history_has_a_limit() {
    let (mut m, a, _) = model();
    m.transact("One", |tx| tx.set(a, "/size", 2u32)).unwrap();
    m.undo().unwrap();
    m.transact("Two", |tx| tx.set(a, "/size", 3u32)).unwrap();
    assert_eq!(m.redo().unwrap(), None);

    m.set_history_limit(3);
    for i in 0..10u32 {
        m.transact(&format!("Step {i}"), |tx| tx.set(a, "/size", 10 + i))
            .unwrap();
    }
    assert_eq!(m.history(), ["Step 7", "Step 8", "Step 9"]);
    while m.undo().unwrap().is_some() {}
    assert_eq!(size(&m, a), 16);
}

#[test]
fn builtin_commands_edit_by_path() {
    let (mut m, a, _) = model();
    let args = |text: String| Node::parse(&text).unwrap();
    let d = a.0;
    m.execute(
        "doc.set",
        &args(format!(r#"{{"doc": {d}, "path": "/size", "value": 9}}"#)),
    )
    .unwrap();
    m.execute(
        "doc.set",
        &args(format!(
            r#"{{"doc": {d}, "path": "/notes", "value": "hi"}}"#
        )),
    )
    .unwrap();
    m.execute(
        "doc.insert",
        &args(format!(
            r#"{{"doc": {d}, "path": "/items/0", "value": "z"}}"#
        )),
    )
    .unwrap();
    let removed = m
        .execute(
            "doc.remove",
            &args(format!(r#"{{"doc": {d}, "path": "/nested"}}"#)),
        )
        .unwrap();
    assert_eq!(removed.to_compact_text(), r#"{"x":0.5}"#);
    m.execute(
        "doc.apply",
        &args(format!(
            r#"{{"doc": {d}, "ops": [{{"op": "replace", "path": "/items/1", "value": "A"}}, {{"op": "remove", "path": "/items/2"}}]}}"#
        )),
    )
    .unwrap();
    assert_eq!(size(&m, a), 9);
    assert_eq!(
        m.get(a, "/items").unwrap().unwrap().to_compact_text(),
        r#"["z","A"]"#
    );
    assert_eq!(
        m.history(),
        [
            "Set Value",
            "Set Value",
            "Insert Value",
            "Remove Value",
            "Edit"
        ]
    );
    while m.undo().unwrap().is_some() {}
    assert_eq!(m.root(a).unwrap(), &thing(GUID_A));

    // Merged commands (a slider sending doc.set).
    for v in 2..6u32 {
        m.execute_merging(
            "doc.set",
            &args(format!(r#"{{"doc": {d}, "path": "/size", "value": {v}}}"#)),
            "slider",
        )
        .unwrap();
    }
    assert_eq!(m.history(), ["Set Value"]);

    let names: Vec<_> = m.commands().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["doc.apply", "doc.insert", "doc.remove", "doc.set"]);
    assert!(matches!(
        m.execute("nope", &Node::Null),
        Err(EditError::UnknownCommand(_))
    ));
    for bad in [
        "null".to_owned(),
        r#"{"path": "/size", "value": 1}"#.to_owned(),
        format!(r#"{{"doc": {d}, "path": "size", "value": 1}}"#),
        format!(r#"{{"doc": {d}, "path": "/size"}}"#),
        format!(r#"{{"doc": {d}, "ops": [{{"op": "jump"}}]}}"#),
    ] {
        let name = if bad.contains("ops") {
            "doc.apply"
        } else {
            "doc.set"
        };
        let e = m.execute(name, &args(bad.clone())).expect_err(&bad);
        assert!(matches!(e, EditError::BadArguments { .. }), "{bad}: {e}");
    }
    assert!(matches!(
        m.execute(
            "doc.set",
            &args(r#"{"doc": 999, "path": "/size", "value": 1}"#.into())
        ),
        Err(EditError::UnknownDocument(DocId(999)))
    ));
}

#[test]
fn saving_writes_canonical_text_and_opening_reads_it() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut m, _, _) = model();
    let file = dir.path().join("sub").join("C.fthing");
    let c = m.create(&file, thing(GUID_A)).unwrap();
    m.transact("Edit", |tx| tx.set(c, "/nested/y", 0.25f32))
        .unwrap();
    m.save(c).expect("save");
    let text = std::fs::read_to_string(&file).expect("written");
    assert_eq!(text, m.root(c).unwrap().to_canonical_text());
    assert!(text.contains("\"y\": 0.25"), "{text}");
    assert!(!file.with_extension("fthing.saving").exists());
    assert_eq!(m.text(c).unwrap(), text);

    let mut other = EditorModel::new();
    other.register_kind(Arc::new(JsonKind::new("fthing", "fe.thing")));
    let opened = other.open(&file).expect("open");
    assert_eq!(other.root(opened).unwrap(), m.root(c).unwrap());
    assert!(!other.is_dirty(opened).unwrap());
    assert_eq!(other.open(&file).unwrap(), opened, "opened once");
    assert_eq!(other.find(&file), Some(opened));
    assert!(matches!(
        m.create(&file, thing(GUID_A)),
        Err(EditError::Failed(_))
    ));

    std::fs::write(dir.path().join("Bad.fthing"), "{ not json").unwrap();
    assert!(matches!(
        other.open(dir.path().join("Bad.fthing")),
        Err(EditError::Parse { .. })
    ));
    std::fs::write(dir.path().join("Wrong.fthing"), r#"{"format": "fe.map"}"#).unwrap();
    assert!(matches!(
        other.open(dir.path().join("Wrong.fthing")),
        Err(EditError::Invalid { .. })
    ));
    assert!(matches!(
        other.open(dir.path().join("x.unknown")),
        Err(EditError::UnknownKind(_))
    ));
    assert!(matches!(
        other.open(dir.path().join("Missing.fthing")),
        Err(EditError::Io { .. })
    ));
}

/// A deterministic random walk of edits, undos and redos on two documents, checked against
/// the snapshots each history position must reproduce.
#[test]
fn random_edits_undo_and_redo_to_their_snapshots() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    let (mut m, a, b) = model();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    // snapshots[i] = (a, b) after i undoable steps; `at` is the current position.
    let mut snapshots = vec![(m.root(a).unwrap().clone(), m.root(b).unwrap().clone())];
    let mut at = 0usize;
    let snapshot = |m: &EditorModel| (m.root(a).unwrap().clone(), m.root(b).unwrap().clone());

    for step in 0..2000 {
        match rng.below(10) {
            0 | 1 => {
                let undone = m.undo().unwrap();
                assert_eq!(undone.is_some(), at > 0, "step {step}");
                at = at.saturating_sub(1);
            }
            2 => {
                let redone = m.redo().unwrap();
                assert_eq!(redone.is_some(), at + 1 < snapshots.len(), "step {step}");
                if redone.is_some() {
                    at += 1;
                }
            }
            _ => {
                let ops = 1 + rng.below(3);
                let mut picks = Vec::new();
                for _ in 0..ops {
                    picks.push((rng.below(2), rng.below(6), rng.next() % 100));
                }
                let result = m.transact("Random", |tx| {
                    for (which, kind, v) in &picks {
                        let doc = if *which == 0 { a } else { b };
                        let len = tx
                            .get(doc, "/items")?
                            .and_then(Node::as_array)
                            .map_or(0, Vec::len);
                        match kind {
                            0 => tx.set(doc, "/size", *v)?,
                            1 => {
                                tx.insert(doc, &format!("/items/{}", *v as usize % (len + 1)), *v)?
                            }
                            2 if len > 0 => {
                                tx.remove(doc, &format!("/items/{}", *v as usize % len))?
                            }
                            3 => tx.set(doc, &format!("/nested/k{}", v % 5), *v)?,
                            4 if tx.get(doc, "/nested/k0")?.is_some() => {
                                tx.remove(doc, "/nested/k0")?
                            }
                            // Sometimes an edit fails part way: nothing of it may stay.
                            5 if *v < 20 => tx.remove(doc, "/does/not/exist")?,
                            _ => tx.replace(doc, "/nested/x", *v)?,
                        }
                    }
                    Ok(())
                });
                if result.is_ok() && snapshot(&m) != snapshots[at] {
                    snapshots.truncate(at + 1);
                    snapshots.push(snapshot(&m));
                    at += 1;
                } else if result.is_ok() {
                    // Changed and changed back within the transaction: still an entry.
                    if m.history().len() > at {
                        snapshots.truncate(at + 1);
                        snapshots.push(snapshot(&m));
                        at += 1;
                    }
                }
            }
        }
        assert_eq!(m.history().len(), at, "step {step}");
        assert_eq!(snapshot(&m), snapshots[at], "step {step}");
    }
    while m.undo().unwrap().is_some() {}
    assert_eq!(snapshot(&m), snapshots[0]);
}
