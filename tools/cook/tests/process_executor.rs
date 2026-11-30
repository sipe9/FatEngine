//! The process executor (D-023) against the real `fe-cook` binary: identical output to the
//! thread executor, and crash isolation (a worker that dies is replaced and the job retried;
//! one that dies twice is reported with the asset's name).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fe_cook::executor::ExecutorKind;
use fe_cook::{CookError, CookRequest, cook_project, default_engine_content_dir};

fn project() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/SampleGame")
}

fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(
                    path.strip_prefix(dir).expect("rel").to_path_buf(),
                    std::fs::read(&path).expect("read"),
                );
            }
        }
    }
    out
}

fn request(out: &Path, executor: ExecutorKind) -> CookRequest {
    let mut r = CookRequest::new(&project(), out, "Win64", "development");
    r.engine_content = Some(default_engine_content_dir());
    r.jobs = 4;
    r.executor = executor;
    r
}

fn processes() -> ExecutorKind {
    ExecutorKind::Processes {
        exe: PathBuf::from(env!("CARGO_BIN_EXE_fe-cook")),
    }
}

/// One test: the crash hooks are environment variables the workers inherit.
#[test]
fn processes_cook_identically_and_isolate_crashes() {
    let tmp = tempfile::tempdir().expect("dir");
    let threads_out = tmp.path().join("threads");
    let procs_out = tmp.path().join("processes");
    let threads = cook_project(&request(&threads_out, ExecutorKind::Threads)).expect("thread cook");
    let procs = cook_project(&request(&procs_out, processes())).expect("process cook");
    assert_eq!(threads.cooked, procs.cooked);
    assert!(!procs.cooked.is_empty());
    assert_eq!(files(&threads_out), files(&procs_out), "outputs differ");
    assert_eq!(
        std::fs::read(fe_cook::db::default_path(&threads_out)).expect("db"),
        std::fs::read(fe_cook::db::default_path(&procs_out)).expect("db"),
        "cook databases differ"
    );

    // A worker that crashes once on an asset: replaced, the job retried, the cook succeeds.
    let marker = tmp.path().join("crashed-once");
    // SAFETY: this test is the only one in its binary, and no other thread reads the
    // environment while it is set (cooks spawn workers, which inherit it).
    unsafe {
        std::env::set_var("FE_COOK_WORKER_CRASH", "Maps/Boot");
        std::env::set_var("FE_COOK_WORKER_CRASH_MARKER", &marker);
    }
    let once_out = tmp.path().join("once");
    let once = cook_project(&request(&once_out, processes())).expect("cook survives one crash");
    assert!(marker.exists(), "the worker really crashed");
    assert_eq!(files(&once_out), files(&threads_out));
    assert_eq!(once.cooked, threads.cooked);

    // Crashing every time: reported with the asset name, no hang, no crash of the cook.
    // SAFETY: as above.
    unsafe { std::env::remove_var("FE_COOK_WORKER_CRASH_MARKER") };
    let err =
        cook_project(&request(&tmp.path().join("always"), processes())).expect_err("crash twice");
    // SAFETY: as above.
    unsafe { std::env::remove_var("FE_COOK_WORKER_CRASH") };
    match err {
        CookError::WorkerCrashed { asset, .. } => assert_eq!(asset, "Maps/Boot"),
        other => panic!("expected a worker crash, got {other}"),
    }
}
