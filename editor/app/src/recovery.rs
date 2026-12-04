//! Autosave and crash recovery for one project (the model does the writing, see
//! [`fe_editor_model::autosave`]; this supplies the folders, the timer and the lock).
//!
//! Everything lives in the project's `Saved/Editor` folder:
//!
//! - `editor.lock`: held open, unshared, for the editor's lifetime, so one editor at a time owns
//!   the project's autosave. A second editor on the same project runs without autosave and
//!   leaves the folders alone. The lock goes with the process, crash or not.
//! - `Autosave/`: this session's autosave, rewritten on a timer. A clean exit deletes it.
//! - `Recovery/`: at startup, an autosave left behind (the last session did not exit cleanly)
//!   moves here, replacing an older one, and is offered for recovery. Autosave never touches
//!   it, so the offer stands however long the user takes, across sessions, until the changes
//!   are recovered or discarded.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fe_editor_model::{EditError, EditorModel, Recoverable};

/// How often the dirty documents are autosaved (only those changed since the last time are
/// written).
pub(crate) const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(10);

/// The project's autosave, owned by this editor.
pub(crate) struct Autosave {
    dir: PathBuf,
    interval: Duration,
    last: Instant,
    /// The last autosave failed (reported once, until one works again).
    failing: bool,
    _lock: File,
}

/// What [`start`] found.
pub(crate) enum Start {
    /// This editor owns the project's autosave; `recoverable` is what the folder `recovery`
    /// offers (empty: nothing).
    Owned {
        autosave: Autosave,
        recovery: PathBuf,
        recoverable: Vec<Recoverable>,
    },
    /// Another editor has the project open.
    Busy,
}

/// A notice for the user after an autosave: it failed, or works again.
#[derive(Debug, PartialEq)]
pub(crate) enum Report {
    Failed(String),
    Recovered,
}

/// Takes the lock in `saved` (`Saved/Editor`), moves a left-behind autosave to `Recovery/`,
/// and lists what it offers.
pub(crate) fn start(saved: &Path, interval: Duration) -> Result<Start, EditError> {
    let io = |file: &Path| {
        let file = file.to_path_buf();
        move |error| EditError::Io { file, error }
    };
    std::fs::create_dir_all(saved).map_err(io(saved))?;
    let lock_file = saved.join("editor.lock");
    let lock = match lock(&lock_file) {
        Ok(lock) => lock,
        Err(e) if is_sharing_violation(&e) => return Ok(Start::Busy),
        Err(e) => return Err(io(&lock_file)(e)),
    };
    let autosave = saved.join("Autosave");
    let recovery = saved.join("Recovery");
    if autosave.join("autosave.json").is_file() {
        if recovery.exists() {
            std::fs::remove_dir_all(&recovery).map_err(io(&recovery))?;
        }
        std::fs::rename(&autosave, &recovery).map_err(io(&autosave))?;
    } else if autosave.exists() {
        // Copies without a manifest: an autosave that never finished its first write.
        std::fs::remove_dir_all(&autosave).map_err(io(&autosave))?;
    }
    let recoverable = fe_editor_model::recoverable(&recovery)?;
    if recoverable.is_empty() && recovery.exists() {
        std::fs::remove_dir_all(&recovery).map_err(io(&recovery))?;
    }
    Ok(Start::Owned {
        autosave: Autosave {
            dir: autosave,
            interval,
            last: Instant::now(),
            failing: false,
            _lock: lock,
        },
        recovery,
        recoverable,
    })
}

impl Autosave {
    /// Autosaves when the interval has passed since the last time; returns a notice when an
    /// autosave failed for the first time, or worked again after failing.
    pub(crate) fn tick(&mut self, model: &mut EditorModel, now: Instant) -> Option<Report> {
        if now.duration_since(self.last) < self.interval {
            return None;
        }
        self.last = now;
        match model.autosave(&self.dir) {
            Ok(_) if self.failing => {
                self.failing = false;
                Some(Report::Recovered)
            }
            Ok(_) => None,
            Err(e) if !self.failing => {
                self.failing = true;
                Some(Report::Failed(e.to_string()))
            }
            Err(_) => None,
        }
    }

    /// A clean exit (whatever was unsaved was saved or discarded on purpose): deletes this
    /// session's autosave and lets go of the lock.
    pub(crate) fn finish(self) -> Result<(), EditError> {
        fe_editor_model::discard_autosave(&self.dir)?;
        let _ = std::fs::remove_dir(&self.dir);
        Ok(())
    }
}

/// Opens the lock file with no sharing: a second editor's open fails while this one lives.
fn lock(file: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let mut lock = options.open(file)?;
    use std::io::Write;
    let _ = writeln!(lock, "fe-editor process {}", std::process::id());
    Ok(lock)
}

fn is_sharing_violation(e: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
    matches!(e.raw_os_error(), Some(32 | 33))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fe_editor_model::{JsonKind, Node};

    use super::*;

    fn model() -> EditorModel {
        let mut m = EditorModel::new();
        m.register_kind(Arc::new(JsonKind::new("fthing", "fe.thing")));
        m
    }

    /// A model with `file` open and edited.
    fn edited(file: &Path) -> EditorModel {
        let mut m = model();
        let doc = m.open(file).unwrap();
        let args = format!(r#"{{"doc": {}, "path": "/size", "value": 7}}"#, doc.0);
        m.execute("doc.set", &Node::parse(&args).unwrap()).unwrap();
        m
    }

    fn owned(start: Start) -> (Autosave, PathBuf, Vec<Recoverable>) {
        match start {
            Start::Owned {
                autosave,
                recovery,
                recoverable,
            } => (autosave, recovery, recoverable),
            Start::Busy => panic!("busy"),
        }
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("A.fthing");
        std::fs::write(
            &file,
            r#"{"format": "fe.thing", "schema_version": 1, "guid": "d6eaf7e1-21bb-4cc1-b6b4-7c95d4fb8be5", "size": 1}"#,
        )
        .unwrap();
        let saved = dir.path().join("Saved/Editor");
        (dir, file, saved)
    }

    #[test]
    fn a_clean_exit_leaves_nothing_to_recover() {
        let (_dir, file, saved) = setup();
        let (mut autosave, _, recoverable) = owned(start(&saved, Duration::ZERO).unwrap());
        assert!(recoverable.is_empty());
        let mut m = edited(&file);
        assert_eq!(autosave.tick(&mut m, Instant::now()), None);
        assert!(saved.join("Autosave/autosave.json").is_file());
        autosave.finish().unwrap();
        assert!(!saved.join("Autosave").exists());
        let (_, recovery, recoverable) = owned(start(&saved, Duration::ZERO).unwrap());
        assert!(recoverable.is_empty() && !recovery.exists());
    }

    #[test]
    fn a_crash_leaves_its_autosave_to_recover_until_decided() {
        let (_dir, file, saved) = setup();
        let (mut autosave, _, _) = owned(start(&saved, Duration::ZERO).unwrap());
        autosave.tick(&mut edited(&file), Instant::now());
        drop(autosave); // a crash: no finish

        let (mut autosave, recovery, recoverable) = owned(start(&saved, Duration::ZERO).unwrap());
        assert_eq!(recoverable.len(), 1);
        assert_eq!(recoverable[0].file, file);
        assert!(recovery.join("autosave.json").is_file());
        assert!(!saved.join("Autosave").exists(), "moved, not copied");
        // The new session's autosave and exit leave the offer alone.
        autosave.tick(&mut edited(&file), Instant::now());
        autosave.finish().unwrap();
        let (_, _, recoverable) = owned(start(&saved, Duration::ZERO).unwrap());
        assert_eq!(recoverable.len(), 1, "still offered");
    }

    #[test]
    fn the_timer_waits_for_its_interval() {
        let (_dir, file, saved) = setup();
        let (mut autosave, _, _) = owned(start(&saved, Duration::from_secs(60)).unwrap());
        let mut m = edited(&file);
        autosave.tick(&mut m, Instant::now());
        assert!(!saved.join("Autosave/autosave.json").exists(), "not yet");
        autosave.tick(&mut m, Instant::now() + Duration::from_secs(61));
        assert!(saved.join("Autosave/autosave.json").is_file());
    }

    #[cfg(windows)]
    #[test]
    fn a_second_editor_on_the_project_is_busy() {
        let (_dir, _file, saved) = setup();
        let first = owned(start(&saved, Duration::ZERO).unwrap());
        assert!(matches!(
            start(&saved, Duration::ZERO).unwrap(),
            Start::Busy
        ));
        drop(first);
        assert!(matches!(
            start(&saved, Duration::ZERO).unwrap(),
            Start::Owned { .. }
        ));
    }
}
