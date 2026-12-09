//! A UI's session against the editor model: the protocol's rules, and a random walk of
//! requests, outside changes, UI reloads and bad messages after which the mirror rebuilt
//! from the messages must equal the model, after every step. The walk's transcript is then
//! replayed through the TypeScript mirror (`editor/ui/src/ipc/replay.ts`) under Node.

use std::path::{Path as FilePath, PathBuf};
use std::process::Command;
use std::sync::Arc;

use fe_editor_ipc::{
    DiskConflict, ErrorCode, MAX_PREVIEW_SIZE, Mirror, PROTOCOL_VERSION, PreviewAsk, RecoveryEntry,
    RendererState, Reply, ServerMessage, Session, Snapshot, StackPreviews, content,
};
use fe_editor_model::{DiskChange, EditorModel, JsonKind, Node, Path};
use serde_json::{Value, json};

const GUIDS: [&str; 4] = [
    "d6eaf7e1-21bb-4cc1-b6b4-7c95d4fb8be5",
    "2b7f3c1a-9e4d-4c8b-a1f2-3d5e6f708192",
    "8c1d2e3f-4a5b-4c6d-9e7f-801a2b3c4d5e",
    "f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b",
];

fn thing(guid: &str) -> String {
    format!(
        r#"{{"format": "fe.thing", "schema_version": 1, "guid": "{guid}", "size": 1, "items": ["a", "b"], "nested": {{"x": 0.5}}}}"#
    )
}

fn model() -> EditorModel {
    let mut m = EditorModel::new();
    m.register_kind(Arc::new(JsonKind::new("fthing", "fe.thing")));
    m
}

/// Sends `request` as message `id`; returns what came back, parsed.
fn send(s: &mut Session, m: &mut EditorModel, id: u64, request: Value) -> Vec<ServerMessage> {
    let text = json!({"id": id, "request": request}).to_string();
    s.handle_text(m, &text)
        .iter()
        .map(|t| serde_json::from_str(t).expect("the core sends messages"))
        .collect()
}

fn hello(s: &mut Session, m: &mut EditorModel) -> Snapshot {
    match send(
        s,
        m,
        1,
        json!({"type": "hello", "protocol": PROTOCOL_VERSION}),
    )
    .as_slice()
    {
        [
            ServerMessage::Reply {
                reply: Reply::Welcome { snapshot, .. },
                ..
            },
        ] => snapshot.clone(),
        other => panic!("not a welcome: {other:?}"),
    }
}

#[test]
fn hello_comes_first_and_checks_the_protocol() {
    let mut m = model();
    let mut s = Session::new();
    let error = |out: &[ServerMessage]| match out {
        [ServerMessage::Error { id, error }] => (*id, error.code),
        other => panic!("not an error: {other:?}"),
    };
    let out = send(&mut s, &mut m, 7, json!({"type": "undo"}));
    assert_eq!(error(&out), (Some(7), ErrorCode::Protocol));
    let out = send(&mut s, &mut m, 8, json!({"type": "hello", "protocol": 99}));
    assert_eq!(error(&out), (Some(8), ErrorCode::Protocol));
    assert!(!s.greeted());
    let snapshot = hello(&mut s, &mut m);
    assert!(snapshot.documents.is_empty());
    assert!(snapshot.commands.iter().any(|c| c.name == "doc.set"));
    assert!(s.greeted());
    // Text that is not a request: an error with its id when it has one.
    let mut bad = |text: &str| s.handle_text(&mut m, text);
    let out = bad("not json");
    assert!(
        out[0].contains(r#""id":null"#) && out[0].contains("bad_message"),
        "{out:?}"
    );
    let out = bad(r#"{"id": 3, "request": {"type": "fly"}}"#);
    assert!(
        out[0].contains(r#""id":3"#) && out[0].contains("bad_message"),
        "{out:?}"
    );
    // Unknown fields are refused (serde lets them through on unit variants such as `undo`).
    let out = bad(r#"{"id": 4, "request": {"type": "close", "doc": 1, "extra": 1}}"#);
    assert!(out[0].contains("bad_message"), "{out:?}");
}

#[test]
fn viewports_reach_the_host_and_the_renderer_state_reaches_the_ui() {
    let mut m = model();
    let mut s = Session::new();
    // Before hello, the renderer's state is kept for the snapshot, not sent.
    assert!(s.set_renderer(RendererState::Starting).is_empty());
    let snapshot = hello(&mut s, &mut m);
    assert_eq!(snapshot.renderer, RendererState::Starting);
    let mut mirror = Mirror::from_snapshot(snapshot);

    assert!(s.take_viewports().is_none());
    let place = |x: f64| {
        json!({"type": "viewports", "dpr": 1.5, "viewports": [
            {"id": "main", "doc": null, "x": x, "y": 20.0, "width": 300.0, "height": 200.0},
        ], "occluders": [{"x": 5.0, "y": 6.0, "width": 7.0, "height": 8.0}]})
    };
    let out = send(&mut s, &mut m, 2, place(10.0));
    assert!(
        matches!(
            out.as_slice(),
            [ServerMessage::Reply {
                reply: Reply::Done,
                ..
            }]
        ),
        "{out:?}"
    );
    // The host takes the latest layout once.
    send(&mut s, &mut m, 3, place(40.0));
    let layout = s.take_viewports().expect("a layout");
    assert_eq!((layout.dpr, layout.viewports.len()), (1.5, 1));
    assert_eq!(
        (layout.viewports[0].id.as_str(), layout.viewports[0].x),
        ("main", 40.0)
    );
    assert_eq!(layout.occluders.len(), 1);
    assert_eq!(layout.occluders[0].height, 8.0);
    assert!(s.take_viewports().is_none());
    // A layout with unknown fields is refused.
    let out = send(
        &mut s,
        &mut m,
        4,
        json!({"type": "viewports", "dpr": 1.0, "viewports": [
            {"id": "main", "doc": null, "x": 0, "y": 0, "width": 1, "height": 1, "z": 0},
        ], "occluders": []}),
    );
    assert!(
        matches!(out.as_slice(), [ServerMessage::Error { .. }]),
        "{out:?}"
    );

    // A change of state goes out once and reaches the mirror; the same state again does not.
    let ready = RendererState::Ready {
        adapter: "Test GPU".to_owned(),
    };
    let out = s.set_renderer(ready.clone());
    assert_eq!(out.len(), 1);
    mirror.receive(&out[0]).expect("the mirror takes it");
    assert_eq!(mirror.snapshot().renderer, ready);
    assert!(s.set_renderer(ready.clone()).is_empty());
    // A reloaded UI gets it in its snapshot.
    let mut again = Session::new();
    again.set_renderer(ready.clone());
    assert_eq!(hello(&mut again, &mut m).renderer, ready);
}

#[test]
fn files_lists_what_open_can_open_by_the_path_documents_will_have() {
    let dir = tempfile::tempdir().unwrap();
    let content = dir.path().join("Content");
    std::fs::create_dir_all(content.join("Maps/Sub")).unwrap();
    std::fs::write(content.join("Maps/Sub/B.fthing"), thing(GUIDS[1])).unwrap();
    std::fs::write(content.join("A.fthing"), thing(GUIDS[0])).unwrap();
    std::fs::write(content.join("Maps/notes.txt"), "not an asset").unwrap();
    let mut m = model();

    // Without a content folder: no root, no files.
    let mut s = Session::new();
    hello(&mut s, &mut m);
    let out = send(&mut s, &mut m, 2, json!({"type": "files"}));
    assert!(
        matches!(&out[..], [ServerMessage::Reply { reply: Reply::Files { root: None, files, .. }, .. }] if files.is_empty()),
        "{out:?}"
    );

    // Sorted by name, other files left out; an entry opens as a document with its path.
    let mut s = Session::with_content(&content);
    hello(&mut s, &mut m);
    let out = send(&mut s, &mut m, 3, json!({"type": "files"}));
    let [
        ServerMessage::Reply {
            reply:
                Reply::Files {
                    root,
                    files,
                    folders,
                    engine,
                },
            ..
        },
    ] = out.as_slice()
    else {
        panic!("not files: {out:?}");
    };
    assert_eq!(root.as_deref(), Some(content.as_path()));
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["A.fthing", "Maps/Sub/B.fthing"]);
    // Every folder, empty or not.
    assert_eq!(folders, &["Maps", "Maps/Sub"]);
    // No engine content folder, so no engine files.
    assert!(engine.is_empty());
    // Each with its header: what an asset picker offers and a reference holds.
    assert_eq!(files[1].format.as_deref(), Some("fe.thing"));
    assert_eq!(
        files[1].guid.map(|g| g.to_string()).as_deref(),
        Some(GUIDS[1])
    );
    let out = send(
        &mut s,
        &mut m,
        4,
        json!({"type": "open", "file": files[1].path}),
    );
    let Some(ServerMessage::Reply {
        reply: Reply::Doc { doc },
        ..
    }) = out.last()
    else {
        panic!("not opened: {out:?}");
    };
    assert_eq!(m.file(*doc).unwrap(), files[1].path);

    // The engine's content lists apart, named as references resolve it (`Engine/...`), and
    // opens like the project's.
    let engine_dir = dir.path().join("Engine");
    std::fs::create_dir_all(engine_dir.join("Materials")).unwrap();
    std::fs::write(engine_dir.join("Materials/C.fthing"), thing(GUIDS[2])).unwrap();
    let mut s = Session::with_content(&content);
    s.set_engine_content(&engine_dir);
    hello(&mut s, &mut m);
    let out = send(&mut s, &mut m, 5, json!({"type": "files"}));
    let [
        ServerMessage::Reply {
            reply: Reply::Files { files, engine, .. },
            ..
        },
    ] = out.as_slice()
    else {
        panic!("not files: {out:?}");
    };
    assert_eq!(files.len(), 2, "the project's files are only the project's");
    let names: Vec<&str> = engine.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["Engine/Materials/C.fthing"]);
    assert_eq!(
        engine[0].guid.map(|g| g.to_string()).as_deref(),
        Some(GUIDS[2])
    );

    // A folder that cannot be read is an io error.
    let mut s = Session::with_content(dir.path().join("Missing"));
    hello(&mut s, &mut m);
    let out = send(&mut s, &mut m, 5, json!({"type": "files"}));
    assert!(
        matches!(&out[..], [.., ServerMessage::Error { error, .. }] if error.code == ErrorCode::Io),
        "{out:?}"
    );
}

#[test]
fn events_come_before_the_reply_and_errors_name_what_failed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("A.fthing");
    std::fs::write(&file, thing(GUIDS[0])).unwrap();
    let mut m = model();
    let mut s = Session::new();
    hello(&mut s, &mut m);
    let out = send(&mut s, &mut m, 2, json!({"type": "open", "file": file}));
    let [
        ServerMessage::Events { events },
        ServerMessage::Reply { id: 2, reply },
    ] = out.as_slice()
    else {
        panic!("{out:?}")
    };
    let Reply::Doc { doc } = reply else {
        panic!("{reply:?}")
    };
    assert!(
        matches!(&events[0], fe_editor_model::Event::Opened { doc: d, root, .. } if d == doc && root.get(&Path::parse("/size").unwrap()).is_some())
    );

    let set = json!({"type": "execute", "command": "doc.set",
        "arguments": {"doc": doc, "path": "/size", "value": 2}});
    let out = send(&mut s, &mut m, 3, set);
    assert!(matches!(
        out.as_slice(),
        [
            ServerMessage::Events { .. },
            ServerMessage::Reply { id: 3, .. }
        ]
    ));

    // A failed edit changes nothing: no events, and the error names the document and path.
    let insert = json!({"type": "execute", "command": "doc.insert",
        "arguments": {"doc": doc, "path": "/items/9", "value": 1}});
    let out = send(&mut s, &mut m, 4, insert);
    let [ServerMessage::Error { id: Some(4), error }] = out.as_slice() else {
        panic!("{out:?}")
    };
    assert_eq!(error.code, ErrorCode::Op);
    assert_eq!(error.doc, Some(*doc));
    assert_eq!(error.path, Some(Path::parse("/items/9").unwrap()));
    let out = send(&mut s, &mut m, 5, json!({"type": "close", "doc": 99}));
    assert!(
        matches!(&out[..], [ServerMessage::Error { error, .. }] if error.code == ErrorCode::UnknownDocument)
    );

    // Changes outside requests come through `pump`; a UI that says hello again starts over.
    m.transact("Script", |tx| tx.set(*doc, "/size", 3u32))
        .unwrap();
    assert!(matches!(
        s.pump(&mut m).as_slice(),
        [ServerMessage::Events { .. }]
    ));
    assert!(s.pump(&mut m).is_empty());
    m.transact("Script", |tx| tx.set(*doc, "/size", 4u32))
        .unwrap();
    let again = hello(&mut s, &mut m);
    assert_eq!(again.undo.as_deref(), Some("Script"));
    assert!(s.pump(&mut m).is_empty(), "the snapshot held those events");
}

// ----------------------------------------------------------------------------------------
// The random walk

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
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Field names, some that need escaping in a pointer, some integer-like (JavaScript orders
/// those first), and one that must stay a field in JavaScript.
const KEYS: [&str; 8] = ["a", "b", "c", "0", "10", "x~y", "p/q", "__proto__"];

fn random_value(rng: &mut Rng, depth: u32) -> Value {
    match rng.below(if depth >= 2 { 5 } else { 7 }) {
        0 => Value::Null,
        1 => json!(rng.chance(50)),
        2 => json!(rng.below(1000) as i64 - 500),
        3 => json!((rng.below(10_000) as f64) / 64.0 - 20.0),
        4 => json!(format!("s{}", rng.below(100))),
        5 => Value::Array(
            (0..rng.below(4))
                .map(|_| random_value(rng, depth + 1))
                .collect(),
        ),
        _ => {
            let mut object = serde_json::Map::new();
            for _ in 0..rng.below(4) {
                object.insert(rng.pick(&KEYS).to_string(), random_value(rng, depth + 1));
            }
            Value::Object(object)
        }
    }
}

/// A path to some node of `root` (any depth, the root included), or (`missing`) one that
/// is not there.
fn random_path(rng: &mut Rng, root: &Node, missing: bool) -> Path {
    let mut path = Path::root();
    let mut node = root;
    loop {
        let children: Vec<String> = match node {
            Node::Object(o) => o.keys().map(str::to_owned).collect(),
            Node::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
            _ => Vec::new(),
        };
        if children.is_empty() || rng.chance(30) {
            break;
        }
        let token = rng.pick(&children).clone();
        node = node.child(&token).expect("listed");
        path = path.child(token);
    }
    if missing {
        path = path.child(format!("missing{}", rng.below(3)));
    }
    path
}

/// A path at which to insert into some container of `root`: a new field, or an array index
/// (`-`, in range, or past the end).
fn insert_path(rng: &mut Rng, root: &Node) -> Path {
    for _ in 0..8 {
        let parent = random_path(rng, root, false);
        match root.get(&parent) {
            Some(Node::Object(_)) => return parent.child(*rng.pick(&KEYS)),
            Some(Node::Array(a)) => {
                let token = match rng.below(4) {
                    0 => "-".to_owned(),
                    1 => (a.len() + 1).to_string(),
                    _ => rng.below(a.len() + 1).to_string(),
                };
                return parent.child(token);
            }
            _ => {}
        }
    }
    Path::root().child("c")
}

/// The walk's state: the core (model and session), what it sent, and the mirror of it.
struct Walk {
    _dir: tempfile::TempDir,
    files: Vec<PathBuf>,
    model: EditorModel,
    session: Session,
    mirror: Mirror,
    next_id: u64,
    /// Every text the core sent, in order.
    messages: Vec<String>,
    /// The core's snapshot after a message (its index), where the mirror must match it.
    checkpoints: Vec<(usize, Snapshot)>,
}

impl Walk {
    fn new() -> Walk {
        let dir = tempfile::tempdir().expect("temp dir");
        let files: Vec<PathBuf> = GUIDS
            .iter()
            .enumerate()
            .map(|(i, guid)| {
                let file = dir.path().join(format!("T{i}.fthing"));
                std::fs::write(&file, thing(guid)).expect("write");
                file
            })
            .collect();
        let mut model = model();
        model.set_history_limit(64);
        Walk {
            _dir: dir,
            files,
            model,
            session: Session::new(),
            mirror: Mirror::default(),
            next_id: 1,
            messages: Vec::new(),
            checkpoints: Vec::new(),
        }
    }

    fn take(&mut self, texts: Vec<String>) {
        for text in texts {
            let message: ServerMessage =
                serde_json::from_str(&text).expect("the core sends messages");
            self.mirror
                .receive(&message)
                .expect("the mirror follows the core");
            self.messages.push(text);
        }
    }

    fn text(&mut self, text: &str) {
        let out = self.session.handle_text(&mut self.model, text);
        self.take(out);
    }

    fn request(&mut self, request: Value) {
        let id = self.next_id;
        self.next_id += 1;
        self.text(&json!({"id": id, "request": request}).to_string());
    }

    fn execute(&mut self, command: &str, arguments: Value) {
        self.request(json!({"type": "execute", "command": command, "arguments": arguments}));
    }

    fn pump(&mut self) {
        let out = self.session.pump_text(&mut self.model);
        self.take(out);
    }

    /// The host's file watcher reports these documents.
    fn watch(&mut self, docs: &[fe_editor_model::DocId]) {
        let out = self.session.check_disk(&mut self.model, docs);
        let texts = out.iter().map(ServerMessage::to_text).collect();
        self.take(texts);
    }

    /// The mirror equals the model and the session (field order included); recorded for the
    /// replay.
    fn check(&mut self, step: usize) {
        if !self.session.greeted() {
            return;
        }
        let core = self.session.snapshot(&self.model);
        assert_eq!(
            self.mirror.snapshot(),
            core,
            "step {step}: the mirror parted from the core"
        );
        if let Some(last) = self.messages.len().checked_sub(1)
            && self
                .checkpoints
                .last()
                .is_none_or(|(after, _)| *after != last)
        {
            self.checkpoints.push((last, core));
        }
    }

    fn open_docs(&self) -> Vec<fe_editor_model::DocId> {
        self.model.documents()
    }

    fn transcript(&self) -> Value {
        json!({
            "messages": self.messages,
            "checkpoints": self.checkpoints.iter()
                .map(|(after, snapshot)| json!({"after": after, "snapshot": snapshot}))
                .collect::<Vec<_>>(),
        })
    }
}

/// One random step of what a UI, scripts and the file system do to the core.
fn step(w: &mut Walk, rng: &mut Rng) {
    let docs = w.open_docs();
    let doc = (!docs.is_empty()).then(|| *rng.pick(&docs));
    let root = |w: &Walk, doc| w.model.root(doc).expect("open").clone();
    let roll = rng.below(100);
    match (roll, doc) {
        (0..30, Some(doc)) => {
            let root = root(w, doc);
            let missing = rng.chance(15);
            let path = random_path(rng, &root, missing);
            // Now and then a header field, which the kind's check refuses to break.
            let path = if rng.chance(5) {
                Path::parse("/format").unwrap()
            } else {
                path
            };
            let value = random_value(rng, 0);
            w.execute("doc.set", json!({"doc": doc, "path": path, "value": value}));
        }
        (30..42, Some(doc)) => {
            let path = insert_path(rng, &root(w, doc));
            let value = random_value(rng, 1);
            w.execute(
                "doc.insert",
                json!({"doc": doc, "path": path, "value": value}),
            );
        }
        (42..50, Some(doc)) => {
            let missing = rng.chance(10);
            let path = random_path(rng, &root(w, doc), missing);
            w.execute("doc.remove", json!({"doc": doc, "path": path}));
        }
        (50..55, Some(doc)) => {
            // A field inserted at a position, through `doc.apply`.
            let root = root(w, doc);
            let fields = root.as_object().map_or(0, |o| o.len());
            let op = json!({"op": "insert", "path": format!("/k{}", rng.below(4)),
                "value": random_value(rng, 1), "at": rng.below(fields + 2)});
            w.execute("doc.apply", json!({"doc": doc, "ops": [op]}));
        }
        (55..62, Some(doc)) => {
            // A drag: merging edits until sealed.
            let value = rng.below(100);
            w.request(
                json!({"type": "execute", "command": "doc.set", "merge_key": "drag",
                "arguments": {"doc": doc, "path": "/size", "value": value}}),
            );
            if rng.chance(30) {
                w.request(json!({"type": "seal"}));
            }
        }
        (62..67, _) => w.request(json!({"type": "undo"})),
        (67..72, _) => w.request(json!({"type": "redo"})),
        (72..78, Some(doc)) => {
            let root = root(w, doc);
            let item = |rng: &mut Rng| json!({"doc": doc, "path": random_path(rng, &root, false)});
            match rng.below(4) {
                0 => {
                    let items: Vec<Value> = (0..rng.below(3) + 1).map(|_| item(rng)).collect();
                    w.execute("selection.set", json!({"items": items}));
                }
                1 => {
                    let i = item(rng);
                    w.execute("selection.add", i);
                }
                2 => {
                    let i = item(rng);
                    w.execute("selection.remove", i);
                }
                _ => w.execute("selection.clear", json!({})),
            }
        }
        (78..80, Some(doc)) => w.request(json!({"type": "save", "doc": doc})),
        (80..82, _) => w.request(json!({"type": "save_all"})),
        (82..84, Some(doc)) => w.request(json!({"type": "close", "doc": doc})),
        (84..87, _) | (_, None) => {
            let file = rng.pick(&w.files).clone();
            w.request(json!({"type": "open", "file": file}));
        }
        (87..91, Some(doc)) => {
            // The file changes on disk (an external tool, a source control update), then
            // the UI asks for a reload. Sometimes into something the kind refuses.
            let file = w.model.file(doc).expect("open").to_path_buf();
            let i = w
                .files
                .iter()
                .position(|f| same_file(f, &file))
                .expect("a walk file");
            let text = match rng.below(6) {
                0 => "{ not json".to_owned(),
                1 => thing("00000000-0000-0000-0000-000000000000"),
                _ => {
                    let mut value: Value = serde_json::from_str(&thing(GUIDS[i])).unwrap();
                    value[*rng.pick(&KEYS)] = random_value(rng, 0);
                    value.to_string()
                }
            };
            std::fs::write(&file, text).expect("write");
            // The UI asks for a reload, or the file watcher reports it (a clean document
            // reloads; the others wait for a decision, which the UI sometimes makes).
            if rng.chance(50) {
                w.request(json!({"type": "reload", "doc": doc}));
            } else {
                w.watch(&[doc]);
                if let Some(c) = w.session.disk_conflicts().first().copied()
                    && rng.chance(40)
                {
                    w.request(json!({"type": "keep_changes", "doc": c.doc}));
                }
            }
        }
        (91..94, Some(doc)) => {
            // A script edits the model directly; the host pumps its events.
            let value = random_value(rng, 0);
            let _ = w.model.transact("Script", |tx| {
                tx.set(doc, "/script", Node::from_serialize(&value).unwrap())
            });
            w.pump();
        }
        (94..97, _) => {
            let id = w.next_id;
            w.next_id += 1;
            let bad = [
                "not json".to_owned(),
                format!(r#"{{"id": {id}}}"#),
                format!(r#"{{"id": {id}, "request": {{"type": "fly"}}}}"#),
                format!(r#"{{"id": {id}, "request": {{"type": "execute", "command": "nope"}}}}"#),
                format!(r#"{{"id": {id}, "request": {{"type": "close", "doc": 999}}}}"#),
                format!(
                    r#"{{"id": {id}, "request": {{"type": "execute", "command": "doc.set", "arguments": 5}}}}"#
                ),
            ];
            let text = rng.pick(&bad).clone();
            w.text(&text);
        }
        (97..98, _) => w.request(json!({"type": "snapshot"})),
        _ => {
            // The UI reloads; now and then a stale UI with another protocol tries first.
            if rng.chance(30) {
                w.request(json!({"type": "hello", "protocol": PROTOCOL_VERSION + 1}));
            }
            w.request(json!({"type": "hello", "protocol": PROTOCOL_VERSION}));
        }
    }
}

fn same_file(a: &FilePath, b: &FilePath) -> bool {
    std::path::absolute(a).ok() == std::path::absolute(b).ok()
}

/// The walk: 2,000 steps from a fresh core, checked after each.
fn walk() -> Walk {
    let mut w = Walk::new();
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    w.request(json!({"type": "hello", "protocol": PROTOCOL_VERSION}));
    for file in w.files.clone() {
        w.request(json!({"type": "open", "file": file}));
    }
    w.check(0);
    for i in 1..=2000 {
        step(&mut w, &mut rng);
        w.check(i);
    }
    w
}

#[test]
fn the_mirror_follows_a_random_session() {
    let w = walk();
    // The walk reached the corners it is for.
    let all = w.messages.join("\n");
    for needle in [
        r#""event":"opened""#,
        r#""event":"closed""#,
        r#""event":"saved""#,
        r#""event":"selection_changed""#,
        r#""kind":"welcome""#,
        r#""code":"invalid""#,
        r#""code":"op""#,
        r#""code":"parse""#,
        r#""code":"bad_message""#,
        r#""code":"protocol""#,
        r#""label":"Reload "#,
        r#""label":"Script""#,
        r#""type":"disk","changes":[{"#,
        r#""type":"notice""#,
        r#""change":"modified""#,
        r#""at":"#,
    ] {
        assert!(all.contains(needle), "the walk never sent {needle}");
    }
}

/// Edits the first file in a model of its own and autosaves to `dir`, as a session that
/// then crashed.
fn crashed_session(file: &FilePath, dir: &FilePath) {
    let mut m = model();
    let doc = m.open(file).unwrap();
    m.execute(
        "doc.set",
        &Node::parse(&format!(
            r#"{{"doc": {}, "path": "/size", "value": 42}}"#,
            doc.0
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(m.autosave(dir).unwrap(), 1);
}

#[test]
fn autosaved_changes_are_offered_recovered_and_discarded() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("T0.fthing");
    std::fs::write(&file, thing(GUIDS[0])).unwrap();
    let autosave = dir.path().join("Recovery");
    crashed_session(&file, &autosave);

    let mut m = model();
    let mut s = Session::new();
    let found = fe_editor_model::recoverable(&autosave).unwrap();
    assert!(s.set_recovery(&autosave, found).is_empty(), "no UI yet");
    let snap = hello(&mut s, &mut m);
    let entry = RecoveryEntry {
        file: file.clone(),
        new: false,
        disk_changed: false,
    };
    assert_eq!(snap.recovery, [entry]);

    // Nothing to recover for another file: refused, and nothing changes.
    let out = send(
        &mut s,
        &mut m,
        2,
        json!({"type": "recover", "files": [dir.path().join("T9.fthing")]}),
    );
    assert!(
        matches!(out.as_slice(), [ServerMessage::Error { error, .. }] if error.code == ErrorCode::BadArguments)
    );

    let out = send(
        &mut s,
        &mut m,
        3,
        json!({"type": "recover", "files": [file]}),
    );
    let n = out.len();
    assert!(
        matches!(&out[n - 2], ServerMessage::Recovery { recoverable } if recoverable.is_empty())
    );
    let ServerMessage::Reply {
        reply: Reply::Docs { docs },
        ..
    } = &out[n - 1]
    else {
        panic!("not docs: {out:?}");
    };
    let doc = docs[0];
    assert_eq!(
        m.get(doc, "/size").unwrap().and_then(|n| n.as_f64()),
        Some(42.0)
    );
    assert!(m.is_dirty(doc).unwrap());
    assert_eq!(m.undo_label(), Some("Recover T0.fthing"));
    assert!(
        !autosave.exists(),
        "nothing left to recover: the folder is gone"
    );

    // Discarding instead deletes the copies.
    crashed_session(&file, &autosave);
    let mut s = Session::new();
    s.set_recovery(&autosave, fe_editor_model::recoverable(&autosave).unwrap());
    hello(&mut s, &mut model());
    let out = send(&mut s, &mut model(), 2, json!({"type": "discard_recovery"}));
    assert!(matches!(&out[0], ServerMessage::Recovery { recoverable } if recoverable.is_empty()));
    assert!(s.recoverable().is_empty());
    assert!(!autosave.exists());
}

#[test]
fn files_changed_on_disk_reload_clean_documents_and_wait_on_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<PathBuf> = (0..2)
        .map(|i| {
            let f = dir.path().join(format!("T{i}.fthing"));
            std::fs::write(&f, thing(GUIDS[i])).unwrap();
            f
        })
        .collect();
    let mut m = model();
    let mut s = Session::new();
    // A notice before any UI waits for the welcome.
    assert!(s.notify("autosave is off", true).is_empty());
    let out = send(
        &mut s,
        &mut m,
        1,
        json!({"type": "hello", "protocol": PROTOCOL_VERSION}),
    );
    assert!(
        matches!(&out[1], ServerMessage::Notice { text, error: true } if text == "autosave is off")
    );
    let (a, b) = (m.open(&files[0]).unwrap(), m.open(&files[1]).unwrap());
    send(
        &mut s,
        &mut m,
        2,
        json!({"type": "execute", "command": "doc.set",
        "arguments": {"doc": b.0, "path": "/size", "value": 5}}),
    );

    // Both files change; nothing that did not change is reported.
    assert!(s.check_disk(&mut m, &[a, b]).is_empty());
    for (f, g) in files.iter().zip(GUIDS) {
        std::fs::write(f, thing(g).replace(r#""size": 1"#, r#""size": 9"#)).unwrap();
    }
    let out = s.check_disk(&mut m, &[a, b]);
    assert!(
        matches!(&out[0], ServerMessage::Events { .. }),
        "the reload's events first"
    );
    assert_eq!(
        m.get(a, "/size").unwrap().and_then(|n| n.as_f64()),
        Some(9.0),
        "clean: reloaded"
    );
    assert!(!m.is_dirty(a).unwrap());
    assert_eq!(m.undo_label(), Some("Reload T0.fthing"));
    assert_eq!(
        m.get(b, "/size").unwrap().and_then(|n| n.as_f64()),
        Some(5.0),
        "dirty: kept"
    );
    let waiting = [DiskConflict {
        doc: b,
        change: DiskChange::Modified,
    }];
    assert!(out.contains(&ServerMessage::Disk {
        changes: waiting.to_vec()
    }));
    assert!(out.contains(&ServerMessage::Notice {
        text: "Reloaded T0.fthing: it changed on disk".into(),
        error: false
    }));
    assert_eq!(s.snapshot(&m).disk, waiting);

    // Keeping the editor's version settles it.
    let out = send(
        &mut s,
        &mut m,
        3,
        json!({"type": "keep_changes", "doc": b.0}),
    );
    assert_eq!(out[0], ServerMessage::Disk { changes: vec![] });
    assert!(m.is_dirty(b).unwrap());

    // A deleted file waits too, until the document closes.
    std::fs::remove_file(&files[0]).unwrap();
    s.check_disk(&mut m, &[a]);
    assert_eq!(
        s.disk_conflicts(),
        [DiskConflict {
            doc: a,
            change: DiskChange::Deleted
        }]
    );
    let out = send(&mut s, &mut m, 4, json!({"type": "close", "doc": a.0}));
    assert!(out.contains(&ServerMessage::Disk { changes: vec![] }));

    // New content that does not load waits, with an error, even for a clean document.
    send(&mut s, &mut m, 5, json!({"type": "reload", "doc": b.0}));
    std::fs::write(&files[1], "{ not json").unwrap();
    let out = s.check_disk(&mut m, &[b]);
    assert!(
        out.iter()
            .any(|o| matches!(o, ServerMessage::Notice { error: true, .. }))
    );
    assert_eq!(
        s.disk_conflicts(),
        [DiskConflict {
            doc: b,
            change: DiskChange::Modified
        }]
    );
}

/// The same session through the TypeScript client and mirror. Needs Node (24 or later, which
/// runs TypeScript): skipped without it, except in CI.
#[test]
fn the_typescript_mirror_follows_the_same_session() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let replay = root.join("editor/ui/src/ipc/replay.ts");
    let w = walk();
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("transcript.json");
    std::fs::write(&transcript, w.transcript().to_string()).unwrap();
    let output = match Command::new("node").arg(&replay).arg(&transcript).output() {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && std::env::var_os("CI").is_none() => {
            eprintln!("skipped: node not found");
            return;
        }
        Err(e) => panic!("node: {e}"),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "the TypeScript mirror:\n{stdout}{stderr}"
    );
    assert!(
        stdout.contains(&format!("{} checkpoints", w.checkpoints.len())),
        "{stdout}"
    );
}

/// A content file the tests write: `fe.thing` with a `name`, and sidecars when `bulk` names
/// any.
fn named_thing(guid: &str, name: &str, bulk: &[&str]) -> String {
    let bulk: Vec<Value> = bulk
        .iter()
        .map(|f| json!({"file": f, "hash": "00"}))
        .collect();
    json!({"format": "fe.thing", "schema_version": 1, "guid": guid, "name": name, "bulk": bulk})
        .to_string()
}

fn names_of(out: &[ServerMessage]) -> Vec<String> {
    match out.last() {
        Some(ServerMessage::Reply {
            reply: Reply::Names { names },
            ..
        }) => names.clone(),
        other => panic!("not names: {other:?} in {out:?}"),
    }
}

fn error_of(out: &[ServerMessage]) -> String {
    match out.last() {
        Some(ServerMessage::Error { error, .. }) => error.message.clone(),
        other => panic!("not an error: {other:?}"),
    }
}

fn read_json(file: &FilePath) -> Value {
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

#[test]
fn the_content_browser_makes_renames_moves_copies_and_deletes_files() {
    let dir = tempfile::tempdir().unwrap();
    let content = dir.path().join("Content");
    std::fs::create_dir_all(content.join("Meshes")).unwrap();
    std::fs::create_dir_all(content.join("Imported/Rock")).unwrap();
    let mesh = content.join("Meshes/Rock.fthing");
    std::fs::write(&mesh, named_thing(GUIDS[0], "Rock", &["Rock.fthing.bulk"])).unwrap();
    std::fs::write(content.join("Meshes/Rock.fthing.bulk"), "bytes").unwrap();
    // A user of the mesh, by GUID.
    let user = format!(
        r#"{{"format": "fe.thing", "schema_version": 1, "guid": "{}", "name": "User", "mesh": "{}"}}"#,
        GUIDS[1], GUIDS[0]
    );
    std::fs::write(content.join("User.fthing"), user).unwrap();
    // An importer's output.
    std::fs::write(
        content.join("Imported/Rock/Out.fthing"),
        named_thing(GUIDS[2], "Out", &[]),
    )
    .unwrap();
    std::fs::write(
        content.join("Imported/Rock.fimport"),
        r#"{"format": "fe.import", "assets": {"mesh": {"guid": "x", "files": ["Imported/Rock/Out.fthing"]}}}"#,
    )
    .unwrap();
    let mut m = model();
    let mut s = Session::with_content(&content);
    let trashed = std::rc::Rc::new(std::cell::RefCell::new(Vec::<PathBuf>::new()));
    let seen = trashed.clone();
    s.set_trash(move |paths| {
        seen.borrow_mut().extend_from_slice(paths);
        content::delete_for_good(paths)
    });
    hello(&mut s, &mut m);
    let mut id = 10;
    let mut req = |s: &mut Session, m: &mut EditorModel, r: Value| {
        id += 1;
        send(s, m, id, r)
    };

    // The listing marks what an import owns.
    let out = req(&mut s, &mut m, json!({"type": "files"}));
    let Some(ServerMessage::Reply {
        reply: Reply::Files { files, .. },
        ..
    }) = out.last()
    else {
        panic!("{out:?}")
    };
    let out_file = files
        .iter()
        .find(|f| f.name == "Imported/Rock/Out.fthing")
        .unwrap();
    assert_eq!(out_file.managed.as_deref(), Some("Imported/Rock.fimport"));

    // A folder, and a new asset in it with a fresh GUID and its file's name.
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "create_folder", "name": "Props"}),
    );
    assert!(
        matches!(
            out.last(),
            Some(ServerMessage::Reply {
                reply: Reply::Done,
                ..
            })
        ),
        "{out:?}"
    );
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "new_asset", "name": "Props/Crate.fthing",
               "root": {"format": "fe.thing", "schema_version": 1, "guid": GUIDS[3], "name": "x"}}),
    );
    assert_eq!(names_of(&out), ["Props/Crate.fthing"]);
    let crate_json = read_json(&content.join("Props/Crate.fthing"));
    assert_eq!(crate_json["name"], "Crate");
    assert_ne!(crate_json["guid"], GUIDS[3]);
    assert!(m.documents().is_empty(), "written, not left open");
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "create_folder", "name": "Props"}),
    );
    assert!(error_of(&out).contains("already exists"));
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "create_folder", "name": "../Out"}),
    );
    assert!(error_of(&out).contains("not a name"));

    // Rename the open mesh: its sidecar and name follow, and so does its document.
    let doc = m.open(&mesh).unwrap();
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "rename", "name": "Meshes/Rock.fthing", "to": "Meshes/Boulder.fthing"}),
    );
    assert_eq!(names_of(&out), ["Meshes/Boulder.fthing"]);
    let boulder = content.join("Meshes/Boulder.fthing");
    let j = read_json(&boulder);
    assert_eq!(j["name"], "Boulder");
    assert_eq!(j["bulk"][0]["file"], "Boulder.fthing.bulk");
    assert!(content.join("Meshes/Boulder.fthing.bulk").exists());
    assert!(!mesh.exists() && !content.join("Meshes/Rock.fthing.bulk").exists());
    assert_eq!(m.file(doc).unwrap(), boulder);
    assert_eq!(
        m.get(doc, "/name").unwrap().and_then(Node::as_str),
        Some("Boulder")
    );
    assert!(!m.is_dirty(doc).unwrap());
    // The mirror heard: the document's file moved.
    assert!(out.iter().any(|o| matches!(o, ServerMessage::Events { events } if events.iter().any(|e| matches!(e, fe_editor_model::Event::Moved { .. })))));
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "rename", "name": "Meshes/Boulder.fthing", "to": "Meshes/Boulder.fmap"}),
    );
    assert!(error_of(&out).contains("extension"));

    // Unsaved changes refuse a move; saved, the folder moves with the document inside.
    m.transact("Edit", |tx| tx.set(doc, "/extra", 1u32))
        .unwrap();
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "move", "names": ["Meshes"], "folder": "Props"}),
    );
    assert!(error_of(&out).contains("unsaved"), "{out:?}");
    m.save(doc).unwrap();
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "move", "names": ["Meshes"], "folder": "Props"}),
    );
    assert_eq!(names_of(&out), ["Props/Meshes"]);
    assert_eq!(
        m.file(doc).unwrap(),
        content.join("Props/Meshes/Boulder.fthing")
    );
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "move", "names": ["Props"], "folder": "Props/Meshes"}),
    );
    assert!(error_of(&out).contains("into itself"));

    // A copy: beside it, a fresh GUID, its own name and sidecar.
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "duplicate", "name": "Props/Meshes/Boulder.fthing"}),
    );
    assert_eq!(names_of(&out), ["Props/Meshes/Boulder 2.fthing"]);
    let copy = read_json(&content.join("Props/Meshes/Boulder 2.fthing"));
    assert_eq!(copy["name"], "Boulder 2");
    assert_ne!(copy["guid"], GUIDS[0]);
    assert_eq!(copy["bulk"][0]["file"], "Boulder 2.fthing.bulk");
    assert!(content.join("Props/Meshes/Boulder 2.fthing.bulk").exists());

    // References: the user holds the mesh's GUID; the copy holds its own.
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "references", "names": ["Props/Meshes/Boulder.fthing"]}),
    );
    assert_eq!(names_of(&out), ["User.fthing"]);
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "references", "names": ["Props"]}),
    );
    assert_eq!(names_of(&out), ["User.fthing"]);

    // An importer's outputs stay where it put them, but copy freely.
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "delete", "names": ["Imported/Rock/Out.fthing"]}),
    );
    assert!(error_of(&out).contains("Imported/Rock.fimport"));
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "move", "names": ["Imported"], "folder": "Props"}),
    );
    assert!(error_of(&out).contains("owns it"));
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "duplicate", "name": "Imported/Rock/Out.fthing"}),
    );
    assert_eq!(names_of(&out), ["Imported/Rock/Out 2.fthing"]);

    // Delete: the file with its sidecar goes to the trash, and its open document closes.
    let out = req(
        &mut s,
        &mut m,
        json!({"type": "delete", "names": ["Props/Meshes/Boulder.fthing"]}),
    );
    assert!(
        matches!(
            out.last(),
            Some(ServerMessage::Reply {
                reply: Reply::Done,
                ..
            })
        ),
        "{out:?}"
    );
    assert!(m.documents().is_empty());
    let trashed: Vec<String> = trashed
        .borrow()
        .iter()
        .map(|p| content::relative(&content, p))
        .collect();
    assert_eq!(
        trashed,
        [
            "Props/Meshes/Boulder.fthing.bulk",
            "Props/Meshes/Boulder.fthing"
        ]
    );
    assert!(!content.join("Props/Meshes/Boulder.fthing.bulk").exists());
}

#[test]
fn material_previews_queue_the_latest_ask_per_material_for_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let mat = dir.path().join("A.fmat");
    std::fs::write(
        &mat,
        format!(
            r#"{{"format": "fe.material", "schema_version": 1, "guid": "{}"}}"#,
            GUIDS[0]
        ),
    )
    .unwrap();
    let other = dir.path().join("B.fthing");
    std::fs::write(&other, thing(GUIDS[1])).unwrap();
    let mut m = model();
    m.register_kind(Arc::new(JsonKind::new("fmat", "fe.material")));
    let a = m.open(&mat).unwrap();
    let b = m.open(&other).unwrap();
    let mut s = Session::new();
    hello(&mut s, &mut m);
    let ask = |s: &mut Session, m: &mut EditorModel, doc, key, size| {
        send(
            s,
            m,
            2,
            json!({"type": "material_previews", "doc": doc, "key": key, "size": size}),
        )
    };
    let done = |out: &[ServerMessage]| {
        matches!(
            out,
            [ServerMessage::Reply {
                reply: Reply::Done,
                ..
            }]
        )
    };
    assert!(done(&ask(&mut s, &mut m, a, 1, 64)));
    assert!(done(&ask(&mut s, &mut m, a, 2, 96)));
    // Only the latest ask for a document is left for the host.
    assert_eq!(
        s.take_previews(),
        [PreviewAsk {
            doc: a,
            key: 2,
            size: 96
        }]
    );
    assert!(s.take_previews().is_empty());
    // Not a material, or a size out of range: refused, nothing queued.
    for (doc, size) in [(b, 64), (a, 0), (a, MAX_PREVIEW_SIZE + 1)] {
        let out = ask(&mut s, &mut m, doc, 3, size);
        assert!(
            matches!(&out[..], [ServerMessage::Error { error, .. }] if error.code == ErrorCode::BadArguments),
            "{out:?}"
        );
    }
    assert!(s.take_previews().is_empty());
    // The answer carries the key, and the error when there are no thumbnails.
    let ask = PreviewAsk {
        doc: a,
        key: 2,
        size: 96,
    };
    let out = s.material_previews(ask, Err("layer 'Rust': no texture".into()));
    assert!(
        matches!(&out[..], [ServerMessage::MaterialPreviews { doc, key: 2, previews: None, error: Some(e) }] if *doc == a && e.contains("Rust")),
        "{out:?}"
    );
    let previews = StackPreviews {
        base: "data:image/png;base64,AA==".into(),
        layers: Vec::new(),
    };
    let out = s.material_previews(ask, Ok(previews.clone()));
    assert!(
        matches!(&out[..], [ServerMessage::MaterialPreviews { previews: Some(p), error: None, .. }] if *p == previews),
        "{out:?}"
    );
}
