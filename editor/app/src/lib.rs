//! The FatEngine editor (`fe-editor`, docs/features/editor.md).
//!
//! One Win32 window holds a DirectComposition tree with the web UI's visual (a WebView2
//! composition controller, D-018) at the top; the viewports are visuals under it (`viewport`:
//! the runtime renderer, showing the open maps). The
//! UI (`editor/ui`, React) is served from its Vite build (`editor/ui/dist`) on a virtual host,
//! or from the Vite dev server (`--ui-url`, hot reload).
//!
//! The UI holds no authoritative state. Its messages are `fe_editor_ipc` requests, carried as
//! strings by WebView2's `postMessage`; the host hands each to the IPC [`Session`], which runs
//! it against the [`EditorModel`] and returns the events and the reply to post back.
//!
//! The host autosaves the dirty documents to the project's `Saved/Editor/Autosave` on a timer
//! and offers what a session that did not exit cleanly left there for recovery (`recovery`).
//! It watches the content folder, so files changed outside the editor reload or ask first
//! (`watch`).
//!
//! `--auto REPORT` drives the real UI through a scenario (open a map, edit a value, reload the
//! UI, undo, redo, save, a refused edit, recovery, files changed on disk) on a copy of the
//! project's content, checking the model after each step, and writes a JSON report (`fe ci`).
//!
//! [`Session`]: fe_editor_ipc::Session
//! [`EditorModel`]: fe_editor_model::EditorModel

mod args;
pub mod kinds;
#[cfg_attr(not(windows), allow(dead_code))]
mod previews;
mod recovery;

#[cfg(windows)]
mod auto;
#[cfg(windows)]
mod camera;
#[cfg(windows)]
mod gizmo;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod pick;
#[cfg(windows)]
mod trash;
#[cfg(windows)]
mod viewport;
#[cfg(windows)]
mod viewport_input;
#[cfg(windows)]
mod watch;

pub use args::{Args, USAGE, Ui};

/// Exit code: the WebView2 runtime is not installed.
pub const EXIT_NO_WEBVIEW2: i32 = 3;

type BoxError = Box<dyn std::error::Error>;

/// Runs the editor until its window closes (or the automated run ends); returns the exit
/// code.
pub fn run(args: Args) -> Result<i32, Box<dyn std::error::Error>> {
    #[cfg(windows)]
    {
        host::run(args)
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        Err("fe-editor needs Windows for now (WebView2 + DirectComposition, D-018)".into())
    }
}
