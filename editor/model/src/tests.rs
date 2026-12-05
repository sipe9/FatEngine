//! The model's behaviour: transactions, rollback, undo/redo, merging, dirty tracking, events,
//! closing, commands, saving, and a randomized edit/undo/redo run against snapshots.

use std::sync::Arc;

use crate::{DiskChange, DocId, EditError, EditorModel, Event, Item, JsonKind, Node, Op, Path};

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
            Event::HistoryChanged {
                undo: Some("Edit".into()),
                redo: None,
            },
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
            Event::HistoryChanged {
                undo: None,
                redo: Some("Edit".into()),
            },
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
fn set_many_edits_several_documents_as_one_step() {
    let (mut m, a, b) = model();
    let args = Node::parse(&format!(
        r#"{{"edits": [
            {{"doc": {}, "path": "/size", "value": 7}},
            {{"doc": {}, "path": "/size", "value": 8}},
            {{"doc": {}, "path": "/nested/x", "value": 0.25}}
        ]}}"#,
        a.0, b.0, a.0
    ))
    .unwrap();
    m.execute("doc.set_many", &args).unwrap();
    assert_eq!((size(&m, a), size(&m, b)), (7, 8));
    assert_eq!(m.history().last(), Some(&"Set Values"));
    m.undo().unwrap();
    assert_eq!(
        (size(&m, a), size(&m, b)),
        (1, 1),
        "one undo takes back every edit"
    );

    // All or nothing: a bad edit leaves the others undone too.
    let bad = Node::parse(&format!(
        r#"{{"edits": [{{"doc": {}, "path": "/size", "value": 3}}, {{"doc": {}, "path": "/missing/x", "value": 1}}]}}"#,
        a.0, b.0
    ))
    .unwrap();
    assert!(m.execute("doc.set_many", &bad).is_err());
    assert_eq!(size(&m, a), 1);
    let not_a_list = Node::parse(r#"{"edits": 3}"#).unwrap();
    assert!(m.execute("doc.set_many", &not_a_list).is_err());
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
    assert_eq!(
        names,
        [
            "doc.apply",
            "doc.insert",
            "doc.remove",
            "doc.set",
            "doc.set_many",
            "selection.add",
            "selection.clear",
            "selection.remove",
            "selection.set"
        ]
    );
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

/// A deterministic random walk of edits, selections, undos and redos on two documents,
/// checked against the snapshots each history position must reproduce. Inserted values are
/// unique, so a selected element can be followed by its value through the edits.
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
    // Every entry stays (the limit has its own test), so history length counts entries.
    m.set_history_limit(usize::MAX);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let content = |m: &EditorModel| (m.root(a).unwrap().clone(), m.root(b).unwrap().clone());
    let value_of = |m: &EditorModel, item: &Item| m.get(item.doc, &item.path).unwrap().cloned();
    // snapshots[i] = (a, b) after i undoable steps; selections[i] = the selection before and
    // after entry i (what undo and redo restore). `at` is the current position.
    let mut snapshots = vec![content(&m)];
    let mut selections: Vec<(Vec<Item>, Vec<Item>)> = vec![(Vec::new(), Vec::new())];
    let mut at = 0usize;
    let mut unique = 0u64;

    for step in 0..3000 {
        match rng.below(11) {
            0 | 1 => {
                let undone = m.undo().unwrap();
                assert_eq!(undone.is_some(), at > 0, "step {step}");
                if undone.is_some() {
                    assert_eq!(m.selection(), selections[at].0, "step {step}");
                    at -= 1;
                }
            }
            2 => {
                let redone = m.redo().unwrap();
                assert_eq!(redone.is_some(), at + 1 < snapshots.len(), "step {step}");
                if redone.is_some() {
                    at += 1;
                    assert_eq!(m.selection(), selections[at].1, "step {step}");
                }
            }
            3 => {
                // Select an element of either document (or nothing): not an undo step.
                let doc = if rng.below(2) == 0 { a } else { b };
                let len = m
                    .get(doc, "/items")
                    .unwrap()
                    .and_then(Node::as_array)
                    .map_or(0, Vec::len);
                let pick = rng.below(len + 1);
                let item = (pick < len)
                    .then(|| Item::new(doc, Path::parse(&format!("/items/{pick}")).unwrap()));
                let redo = m.redo_label().map(str::to_owned);
                m.select(item).unwrap();
                assert_eq!(m.redo_label(), redo.as_deref(), "selecting keeps redo");
            }
            _ => {
                let ops = 1 + rng.below(3);
                let mut picks = Vec::new();
                for _ in 0..ops {
                    unique += 1;
                    picks.push((rng.below(2), rng.below(6), rng.next() % 100, unique));
                }
                let before = m.selection().to_vec();
                let values: Vec<_> = before.iter().map(|i| value_of(&m, i)).collect();
                let history = m.history().len();
                let result = m.transact("Random", |tx| {
                    for (which, kind, v, u) in &picks {
                        let doc = if *which == 0 { a } else { b };
                        let len = tx
                            .get(doc, "/items")?
                            .and_then(Node::as_array)
                            .map_or(0, Vec::len);
                        match kind {
                            0 => tx.set(doc, "/size", *v)?,
                            1 => tx.insert(
                                doc,
                                &format!("/items/{}", *v as usize % (len + 1)),
                                format!("u{u}"),
                            )?,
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
                if result.is_err() {
                    assert_eq!(m.selection(), before, "step {step}: rolled back");
                }
                // What is still selected is the same element; what was removed is not.
                if m.selection().len() == before.len() {
                    let now: Vec<_> = m.selection().iter().map(|i| value_of(&m, i)).collect();
                    assert_eq!(now, values, "step {step}");
                } else {
                    assert!(m.selection().is_empty(), "step {step}");
                }
                if m.history().len() > history {
                    snapshots.truncate(at + 1);
                    selections.truncate(at + 1);
                    snapshots.push(content(&m));
                    selections.push((before, m.selection().to_vec()));
                    at += 1;
                }
            }
        }
        assert_eq!(m.history().len(), at, "step {step}");
        assert_eq!(content(&m), snapshots[at], "step {step}");
    }
    while m.undo().unwrap().is_some() {}
    assert_eq!(content(&m), snapshots[0]);
}

fn item(doc: DocId, path: &str) -> Item {
    Item::new(doc, Path::parse(path).unwrap())
}

#[test]
fn the_selection_follows_edits_and_undo_restores_it() {
    let (mut m, a, b) = model();
    m.select([item(a, "/items/1"), item(b, "/nested")])
        .expect("select");
    assert!(m.history().is_empty(), "selecting is not an undo step");
    assert_eq!(
        m.drain_events(),
        [Event::SelectionChanged {
            selection: vec![item(a, "/items/1"), item(b, "/nested")]
        }]
    );

    // An insert before the selected element moves it along.
    m.transact("Insert", |tx| tx.insert(a, "/items/0", "z"))
        .unwrap();
    assert_eq!(m.selection(), [item(a, "/items/2"), item(b, "/nested")]);
    assert!(m.drain_events().contains(&Event::SelectionChanged {
        selection: vec![item(a, "/items/2"), item(b, "/nested")]
    }));
    // Removing it deselects it; undo brings it back selected.
    m.transact("Delete", |tx| tx.remove(a, "/items/2")).unwrap();
    assert_eq!(m.selection(), [item(b, "/nested")]);
    m.undo().unwrap();
    assert_eq!(m.selection(), [item(a, "/items/2"), item(b, "/nested")]);
    m.redo().unwrap();
    assert_eq!(m.selection(), [item(b, "/nested")]);

    // A transaction changes documents and the selection together, or neither.
    m.transact("Duplicate", |tx| {
        tx.insert(a, "/items/-", "copy")?;
        tx.select([item(a, "/items/2")])
    })
    .unwrap();
    assert_eq!(m.selection(), [item(a, "/items/2")]);
    m.undo().unwrap();
    assert_eq!(m.selection(), [item(b, "/nested")]);
    let e = m
        .transact("Broken", |tx| {
            tx.clear_selection();
            tx.remove(a, "/missing")
        })
        .unwrap_err();
    assert!(matches!(e, EditError::Op { .. }));
    assert_eq!(m.selection(), [item(b, "/nested")], "rolled back");

    // Only existing nodes can be selected; a repeated item keeps its last place.
    assert!(matches!(
        m.select([item(a, "/nothing")]),
        Err(EditError::NotFound { .. })
    ));
    assert!(matches!(
        m.select([item(DocId(99), "")]),
        Err(EditError::UnknownDocument(_))
    ));
    m.select([item(a, ""), item(b, ""), item(a, "")]).unwrap();
    assert_eq!(m.selection(), [item(b, ""), item(a, "")]);

    // Closing a document deselects what was in it.
    m.drain_events();
    m.close(a).unwrap();
    assert_eq!(m.selection(), [item(b, "")]);
    assert!(m.drain_events().contains(&Event::SelectionChanged {
        selection: vec![item(b, "")]
    }));
}

#[test]
fn selection_commands() {
    let (mut m, a, _) = model();
    let d = a.0;
    let run = |m: &mut EditorModel, name: &str, args: String| {
        m.execute(name, &Node::parse(&args).unwrap())
            .unwrap()
            .to_compact_text()
    };
    assert_eq!(
        run(
            &mut m,
            "selection.set",
            format!(r#"{{"items": [{{"doc": {d}, "path": "/items/0"}}]}}"#)
        ),
        format!(r#"[{{"doc":{d},"path":"/items/0"}}]"#)
    );
    run(
        &mut m,
        "selection.add",
        format!(r#"{{"doc": {d}, "path": "/size"}}"#),
    );
    assert_eq!(m.selection(), [item(a, "/items/0"), item(a, "/size")]);
    run(
        &mut m,
        "selection.remove",
        format!(r#"{{"doc": {d}, "path": "/items/0"}}"#),
    );
    assert_eq!(m.selection(), [item(a, "/size")]);
    assert_eq!(run(&mut m, "selection.clear", "{}".into()), "[]");
    assert!(m.history().is_empty());
    let e = m
        .execute(
            "selection.set",
            &Node::parse(r#"{"items": [{"doc": "x"}]}"#).unwrap(),
        )
        .unwrap_err();
    assert!(matches!(e, EditError::BadArguments { .. }), "{e}");
}

/// A saved `fthing` file opened in a fresh model.
fn opened(dir: &std::path::Path) -> (EditorModel, DocId, std::path::PathBuf) {
    let file = dir.join("T.fthing");
    std::fs::write(&file, thing(GUID_A).to_canonical_text()).unwrap();
    let mut m = EditorModel::new();
    m.register_kind(Arc::new(JsonKind::new("fthing", "fe.thing")));
    let doc = m.open(&file).unwrap();
    m.drain_events();
    (m, doc, file)
}

/// `thing` with `size` set (as another tool would write it).
fn thing_sized(size: u32) -> String {
    let mut t = thing(GUID_A);
    *t.get_mut(&Path::parse("/size").unwrap()).unwrap() = Node::from(size);
    t.to_canonical_text()
}

#[test]
fn files_changed_on_disk_reload_as_undoable_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, doc, file) = opened(dir.path());
    assert_eq!(m.disk_change(doc).unwrap(), None);
    m.transact("Edit", |tx| tx.set(doc, "/size", 2u32)).unwrap();
    m.save(doc).unwrap();
    assert_eq!(m.disk_change(doc).unwrap(), None, "our own save");

    // Changed by another tool while clean: reload, and the document is clean.
    std::fs::write(&file, thing_sized(7)).unwrap();
    assert_eq!(m.disk_change(doc).unwrap(), Some(DiskChange::Modified));
    assert_eq!(m.disk_changes().unwrap(), [(doc, DiskChange::Modified)]);
    m.select([item(doc, "/items/1")]).unwrap();
    m.drain_events();
    m.reload(doc).expect("reload");
    assert_eq!(size(&m, doc), 7);
    assert!(!m.is_dirty(doc).unwrap());
    assert_eq!(m.disk_change(doc).unwrap(), None);
    assert_eq!(m.undo_label(), Some("Reload T.fthing"));
    assert_eq!(
        m.selection(),
        [item(doc, "/items/1")],
        "untouched parts stay selected"
    );
    let events = m.drain_events();
    assert!(
        events.contains(&Event::Changed {
            doc,
            ops: vec![Op::Replace {
                path: Path::parse("/size").unwrap(),
                value: 7u32.into()
            }]
        }),
        "only the difference: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::DirtyChanged { .. }))
    );
    // Undo goes back to the version before the reload, which the file no longer holds.
    m.undo().unwrap();
    assert_eq!(size(&m, doc), 2);
    assert!(m.is_dirty(doc).unwrap());
    m.redo().unwrap();
    assert!(!m.is_dirty(doc).unwrap());

    // Changed while dirty: reloading discards the edits, undo brings them back.
    m.transact("Mine", |tx| tx.set(doc, "/nested/x", 9u32))
        .unwrap();
    std::fs::write(&file, thing_sized(8)).unwrap();
    m.reload(doc).unwrap();
    assert_eq!(size(&m, doc), 8);
    assert_eq!(m.get(doc, "/nested/x").unwrap(), Some(&Node::from(0.5)));
    assert!(!m.is_dirty(doc).unwrap());
    m.undo().unwrap();
    assert_eq!(m.get(doc, "/nested/x").unwrap(), Some(&Node::from(9u32)));
    assert_eq!(size(&m, doc), 7);
    m.redo().unwrap();

    // The same content in another layout: nothing to apply, no history entry.
    let history = m.history().len();
    std::fs::write(&file, m.root(doc).unwrap().to_compact_text()).unwrap();
    assert_eq!(m.disk_change(doc).unwrap(), Some(DiskChange::Modified));
    m.reload(doc).unwrap();
    assert_eq!(m.history().len(), history);
    assert_eq!(m.disk_change(doc).unwrap(), None);

    // A file its kind rejects is not loaded.
    std::fs::write(&file, r#"{"format": "fe.map"}"#).unwrap();
    assert!(matches!(m.reload(doc), Err(EditError::Invalid { .. })));
    assert_eq!(size(&m, doc), 8);
    std::fs::write(&file, "{ broken").unwrap();
    assert!(matches!(m.reload(doc), Err(EditError::Parse { .. })));

    std::fs::remove_file(&file).unwrap();
    assert_eq!(m.disk_change(doc).unwrap(), Some(DiskChange::Deleted));
    assert!(matches!(m.reload(doc), Err(EditError::Io { .. })));

    // A document never saved: no change until a file appears.
    let new = m
        .create(dir.path().join("N.fthing"), thing(GUID_B))
        .unwrap();
    assert_eq!(m.disk_change(new).unwrap(), None);
    std::fs::write(dir.path().join("N.fthing"), "{}").unwrap();
    assert_eq!(m.disk_change(new).unwrap(), Some(DiskChange::Modified));
}

#[test]
fn autosave_keeps_dirty_documents_for_recovery() {
    use crate::autosave::{discard_autosave, recoverable};
    let dir = tempfile::tempdir().unwrap();
    let saves = dir.path().join("Autosave");
    let (mut m, doc, file) = opened(dir.path());
    assert_eq!(m.autosave(&saves).unwrap(), 0, "nothing dirty");
    assert!(recoverable(&saves).unwrap().is_empty());

    m.transact("Edit", |tx| tx.set(doc, "/size", 5u32)).unwrap();
    let new_file = dir.path().join("New.fthing");
    let new = m.create(&new_file, thing(GUID_B)).unwrap();
    assert_eq!(m.autosave(&saves).unwrap(), 2);
    assert_eq!(m.autosave(&saves).unwrap(), 0, "already up to date");
    m.transact("Edit", |tx| tx.set(doc, "/size", 6u32)).unwrap();
    assert_eq!(m.autosave(&saves).unwrap(), 1, "only what changed");
    // A drag merging into one undo entry is still a change to autosave.
    for v in [10u32, 11] {
        m.transact_merging("Drag", "drag", |tx| tx.set(doc, "/size", v))
            .unwrap();
        assert_eq!(m.autosave(&saves).unwrap(), 1, "merged edit {v}");
    }
    m.transact("Edit", |tx| tx.set(doc, "/size", 6u32)).unwrap();
    m.autosave(&saves).unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        thing(GUID_A).to_canonical_text(),
        "the file is untouched"
    );

    // The editor crashes; the next session finds both documents.
    let crashed = (m.text(doc).unwrap(), m.text(new).unwrap());
    drop(m);
    let found = recoverable(&saves).unwrap();
    assert_eq!(found.len(), 2);
    let found_file = found.iter().find(|r| r.file == file).unwrap();
    let found_new = found.iter().find(|r| r.file == new_file).unwrap();
    assert!(!found_file.new && !found_file.disk_changed);
    assert!(found_new.new && !found_new.disk_changed);

    let mut m = EditorModel::new();
    m.register_kind(Arc::new(JsonKind::new("fthing", "fe.thing")));
    let doc = m.recover(found_file).expect("recover");
    let new = m.recover(found_new).expect("recover new");
    assert_eq!((m.text(doc).unwrap(), m.text(new).unwrap()), crashed);
    assert!(m.is_dirty(doc).unwrap() && m.is_dirty(new).unwrap());
    // Recovery is an edit: undo shows the file's version.
    assert_eq!(m.undo_label(), Some("Recover T.fthing"));
    m.undo().unwrap();
    assert_eq!(size(&m, doc), 1);
    assert!(!m.is_dirty(doc).unwrap());
    m.redo().unwrap();

    // Copies follow the documents: saved, undone to clean or closed, they go.
    m.autosave(&saves).unwrap();
    m.save(doc).unwrap();
    m.autosave(&saves).unwrap();
    let left = recoverable(&saves).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].file, new_file);
    m.close(new).unwrap();
    m.autosave(&saves).unwrap();
    assert!(recoverable(&saves).unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(&saves).unwrap().count(),
        0,
        "nothing left behind"
    );

    // A file changed after the autosave is flagged; discarding clears the folder.
    m.transact("Edit", |tx| tx.set(doc, "/size", 3u32)).unwrap();
    m.autosave(&saves).unwrap();
    std::fs::write(&file, thing_sized(42)).unwrap();
    assert!(recoverable(&saves).unwrap()[0].disk_changed);
    discard_autosave(&saves).unwrap();
    assert!(recoverable(&saves).unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&saves).unwrap().count(), 0);
}

#[test]
fn a_clean_document_follows_its_file_when_relocated() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = EditorModel::new();
    m.register_kind(Arc::new(JsonKind::new("fthing", "fe.thing")));
    let old = dir.path().join("A.fthing");
    std::fs::write(&old, thing(GUID_A).to_canonical_text()).unwrap();
    let a = m.open(&old).unwrap();
    m.transact("Set Value", |tx| tx.set(a, "/size", 2u32))
        .unwrap();
    m.save(a).unwrap();
    m.drain_events();

    // The content browser renamed it and changed what follows the file name.
    let new = dir.path().join("Sub").join("B.fthing");
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    let mut moved = m.root(a).unwrap().clone();
    moved.as_object_mut().unwrap().set("size", 3u32.into());
    std::fs::write(&new, moved.to_canonical_text()).unwrap();
    std::fs::remove_file(&old).unwrap();
    m.relocate(a, &new).unwrap();

    assert_eq!(m.file(a).unwrap(), std::path::absolute(&new).unwrap());
    assert_eq!(size(&m, a), 3);
    assert!(!m.is_dirty(a).unwrap());
    assert_eq!(m.disk_change(a).unwrap(), None);
    let events = m.drain_events();
    assert!(matches!(&events[0], Event::Moved { doc, .. } if *doc == a));
    assert!(matches!(&events[1], Event::Changed { doc, .. } if *doc == a));
    // The history stays: undo takes back the size edit, not the move.
    assert_eq!(m.undo().unwrap().as_deref(), Some("Set Value"));
    assert_eq!(m.file(a).unwrap(), std::path::absolute(&new).unwrap());

    // Unsaved changes: refused.
    let (mut m, b, _) = model();
    assert!(m.relocate(b, &new).is_err());
}
