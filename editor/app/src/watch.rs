//! Watches the content folder for changes made outside the editor (another tool, a source
//! control update), through two Win32 change notifications the main loop waits on with its
//! messages: no polling while nothing happens.
//!
//! - **Names** (files added, removed, renamed): the UI lists the files again, when the set of
//!   files the editor can open changed.
//! - **Writes** (any file written): the open documents whose files' time stamp or size moved
//!   are handed to the session, which compares their content with what the model last read
//!   or wrote (`fe_editor_ipc::Session::check_disk`). The model's own saves pass that check.
//!
//! Each fires once things have been quiet for [`SETTLE`], so a burst of writes (a pull, an
//! atomic save through a temporary file) is one check.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use fe_editor_model::{DocId, EditorModel};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification, FindFirstChangeNotificationW,
    FindNextChangeNotification,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::HSTRING;

/// How long the folder must be quiet before a change is acted on.
pub(crate) const SETTLE: Duration = Duration::from_millis(250);

/// A file's modification time and length.
type Stamp = (Option<SystemTime>, u64);

fn stamp(file: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(file).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

/// One change notification, and when it last fired.
struct Notification {
    handle: HANDLE,
    since: Option<Instant>,
}

impl Notification {
    fn new(
        dir: &Path,
        filter: windows::Win32::Storage::FileSystem::FILE_NOTIFY_CHANGE,
    ) -> windows::core::Result<Notification> {
        // SAFETY: a valid path; the handle is closed on drop.
        let handle =
            unsafe { FindFirstChangeNotificationW(&HSTRING::from(dir.as_os_str()), true, filter)? };
        Ok(Notification {
            handle,
            since: None,
        })
    }

    /// True once it has fired and then been quiet for [`SETTLE`].
    fn settled(&mut self, now: Instant) -> bool {
        // SAFETY: our own handle; a zero timeout only polls.
        if unsafe { WaitForSingleObject(self.handle, 0) } == WAIT_OBJECT_0 {
            // SAFETY: as above; re-arms it for the next change.
            let _ = unsafe { FindNextChangeNotification(self.handle) };
            self.since = Some(now);
        }
        match self.since {
            Some(t) if now.duration_since(t) >= SETTLE => {
                self.since = None;
                true
            }
            _ => false,
        }
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        // SAFETY: our own handle, closed once.
        let _ = unsafe { FindCloseChangeNotification(self.handle) };
    }
}

pub(crate) struct ContentWatch {
    dir: PathBuf,
    names: Notification,
    writes: Notification,
    /// Each open document's file stamp when last looked at.
    stamps: HashMap<DocId, Option<Stamp>>,
    /// The files the editor can open, by name, when last listed.
    listing: Vec<PathBuf>,
}

/// What changed, once settled.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    /// The files the editor can open are not the same set.
    pub(crate) files: bool,
    /// Open documents whose files' stamps moved.
    pub(crate) docs: Vec<DocId>,
}

impl ContentWatch {
    pub(crate) fn new(dir: &Path, model: &EditorModel) -> windows::core::Result<ContentWatch> {
        let names = Notification::new(
            dir,
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
        )?;
        // An atomic save renames a temporary file over the old one: a name change too.
        let writes = Notification::new(
            dir,
            FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_FILE_NAME,
        )?;
        Ok(ContentWatch {
            dir: dir.to_path_buf(),
            names,
            writes,
            stamps: HashMap::new(),
            listing: listing(dir, model),
        })
    }

    /// The handles for the main loop to wait on.
    pub(crate) fn handles(&self) -> [HANDLE; 2] {
        [self.names.handle, self.writes.handle]
    }

    /// Notes the stamps of documents opened since the last call, and forgets closed ones.
    /// Called every loop, so a change after a document opened is seen as one.
    pub(crate) fn track(&mut self, model: &EditorModel) {
        let open = model.documents();
        self.stamps.retain(|doc, _| open.contains(doc));
        for doc in open {
            if let (std::collections::hash_map::Entry::Vacant(e), Ok(file)) =
                (self.stamps.entry(doc), model.file(doc))
            {
                e.insert(stamp(file));
            }
        }
    }

    /// What changed, once the folder has been quiet.
    pub(crate) fn poll(&mut self, model: &EditorModel, now: Instant) -> Changes {
        let mut changes = Changes::default();
        if self.names.settled(now) {
            let now_listed = listing(&self.dir, model);
            changes.files = now_listed != self.listing;
            self.listing = now_listed;
        }
        if self.writes.settled(now) {
            for (doc, last) in self.stamps.iter_mut() {
                let Ok(file) = model.file(*doc) else { continue };
                let now_stamp = stamp(file);
                if now_stamp != *last {
                    *last = now_stamp;
                    changes.docs.push(*doc);
                }
            }
            changes.docs.sort();
        }
        changes
    }
}

/// The files under `dir` the model can open, sorted.
fn listing(dir: &Path, model: &EditorModel) -> Vec<PathBuf> {
    fn walk(dir: &Path, model: &EditorModel, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&path, model, out);
            } else if model.can_open(&path) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, model, &mut out);
    out.sort();
    out
}
