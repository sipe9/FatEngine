//! `--auto`: drives the real UI through a scenario on a copy of the project's content and
//! checks the model after each step. Clicks are window mouse messages (the path real input
//! takes: the window procedure forwards them to WebView2), typing is trusted DevTools input,
//! and scripts only read the page (and record the mouse events it gets). The report lists each step with its
//! time and, for a failure, why.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine as _;
use fe_cook::MapSource;
use fe_editor_model::{DocId, EditorModel};
use fe_math::{Camera, Vec3};
use serde_json::{Value, json};
use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use crate::BoxError;
use crate::host::{Host, Pending, WM_AUTO_MOUSE};

/// How long one step may wait for what it expects.
const STEP_TIMEOUT: Duration = Duration::from_secs(20);
/// Between polls of the page or the model.
/// How long a viewport step waits: starting the renderer compiles shaders on a cold cache.
const VIEWPORT_TIMEOUT: Duration = Duration::from_secs(240);
const POLL: Duration = Duration::from_millis(50);

const BOOT: &str = "Maps/Boot.fmap";
const TINT: &str = "/settings/clear_color/0";

/// Counts the releases a page gets (a click waits on the count), and records, for the report
/// of a failure, the mouse events it gets and its errors (uncaught errors, rejected promises
/// and `console.error`, which is where React reports a render that threw). Runs on every
/// page: the first through a step, later ones (after a reload) as the browser creates them.
const RECORDER: &str = r#"(() => {
    if (window.feMouse) return;
    window.feMouse = [];
    window.feErrors = [];
    // Releases seen, so that a click can wait for its release before the next step scrolls.
    // (pointerup: a field that prevents its pointerdown gets no mouse events).
    window.feUps = 0;
    document.addEventListener("pointerup", () => window.feUps++, true);
    const keep = (text) => { if (window.feErrors.length < 20) window.feErrors.push(String(text).slice(0, 2000)); };
    // Each event: its kind, where (or for focus and scroll, the time in ms and, for a scroll,
    // the inspector's scroll height), its target, what is under the point now (another
    // element than the target means a capture), and the inspector's scroll position. Focus
    // moves and inspector scrolls are what can move the page under a click.
    const id = (el) => el?.closest?.("[data-fe-id]")?.dataset.feId ?? null;
    const t0 = performance.now();
    const log = (entry) => {
        window.feMouse.push(entry);
        if (window.feMouse.length > 400) window.feMouse.shift();
    };
    for (const kind of ["mousedown", "mouseup", "click", "gotpointercapture", "lostpointercapture"]) {
        document.addEventListener(kind, (e) => log([kind, e.clientX, e.clientY, id(e.target),
            id(document.elementFromPoint(e.clientX, e.clientY)),
            e.target?.closest?.(".inspector")?.scrollTop ?? null]), true);
    }
    document.addEventListener("focusin", (e) =>
        log(["focusin", Math.round(performance.now() - t0), 0, id(e.target), null, null]), true);
    document.addEventListener("scroll", (e) => {
        if (e.target?.classList?.contains("inspector")) {
            log(["scroll", Math.round(performance.now() - t0), e.target.scrollHeight, id(document.activeElement), null, e.target.scrollTop]);
        }
    }, true);
    window.addEventListener("error", (e) => keep(e.error?.stack ?? e.message));
    window.addEventListener("unhandledrejection", (e) => keep("unhandled rejection: " + (e.reason?.stack ?? e.reason)));
    const error = console.error.bind(console);
    console.error = (...args) => { keep(args.map(String).join(" ")); error(...args); };
})()"#;

/// A check of the model and the content folder.
type Check = fn(&EditorModel, &Path) -> Result<(), String>;

/// A check of the main viewport's camera: now, as the last camera step left it, and the
/// camera that frames its map.
type CameraCheck = fn(&Camera, &Camera, &Camera) -> Result<(), String>;

/// The main viewport's id (`MAIN_VIEWPORT` in the UI).
const VIEWPORT: &str = "main";

enum Step {
    /// Waits until a page expression is true.
    Page(&'static str, &'static str),
    /// Clicks the element with this `data-fe-id`.
    Click(&'static str, &'static str),
    /// Clicks it holding modifier keys (`MK_CONTROL`, `MK_SHIFT`).
    ClickWith(&'static str, &'static str, usize),
    /// Clicks it, then presses again as Windows reports a double-click's second press.
    DoubleClick(&'static str, &'static str),
    /// Clicks a field, selects its text, types over it and presses Enter.
    Type(&'static str, &'static str, &'static str),
    /// Waits until the model passes the check.
    Model(&'static str, Check),
    /// Reloads the UI: it says hello again, and the state is the core's.
    Reload(&'static str),
    /// Saves a screenshot of the page next to the report.
    Screenshot(&'static str),
    /// Runs a script on every page the browser creates from now on.
    OnEveryPage(&'static str, &'static str),
    /// Presses on the element and drags this many CSS pixels right, keeping the button down.
    Drag(&'static str, &'static str, i32),
    /// Presses and releases a key (a DevTools key event; `key` and its Windows key code).
    Key(&'static str, &'static str, i32),
    /// Releases the button a `Drag` holds, where the drag ended.
    Release(&'static str),
    /// Changes files in the content folder, as another tool would.
    Disk(&'static str, Check),
    /// Waits until the main viewport has rendered the map whose path ends with this, and
    /// saves its frame next to the report. Passes at once when the viewports are turned off
    /// (`--gpu none`).
    Viewport(&'static str, &'static str),
    /// Posts a mouse message (with its `MK_` keys) at the main viewport's centre moved by
    /// `dx`, `dy` CSS pixels, through the host's routing.
    ViewportMouse(&'static str, u32, usize, i32, i32),
    /// Turns the wheel over the main viewport's centre by this many notches.
    ViewportWheel(&'static str, i16),
    /// Posts a key message (`WM_KEYDOWN` or `WM_KEYUP`, a virtual-key code) to the window.
    WindowKey(&'static str, u32, u16),
    /// Waits this many milliseconds.
    Wait(&'static str, u64),
    /// Waits until the main viewport's camera passes the check, then remembers it. Passes at
    /// once when the viewports are turned off.
    Camera(&'static str, CameraCheck),
    /// Clicks (a left press and release, with these `MK_` keys) where the main viewport shows
    /// this world point, through the host's routing. Passes at once when the viewports are
    /// turned off.
    ViewportClickAt(&'static str, [f32; 3], usize),
    /// Waits until the selection is exactly these paths (as a viewport click left it). Passes
    /// at once when the viewports are turned off.
    ViewportSelected(&'static str, &'static [&'static str]),
    /// Moves the mouse (no button down) to where the main viewport shows this world point.
    /// Passes at once when the viewports are turned off.
    ViewportHoverAt(&'static str, [f32; 3]),
    /// Waits until the main viewport hovers this placement (`None`: none). Passes at once
    /// when the viewports are turned off.
    ViewportHovered(&'static str, Option<usize>),
    /// Waits until the main viewport shows this debug view (`off`: the lit picture). Passes at
    /// once when the viewports are turned off.
    ViewportDebug(&'static str, &'static str),
    /// Waits until the main viewport's view draws these 3D lines: grid, selection bounds,
    /// lights. Passes at once when the viewports are turned off.
    ViewportLines(&'static str, [bool; 3]),
    /// Waits until the main viewport is in game view (`true`: no lines or outlines) or not.
    /// Passes at once when the viewports are turned off.
    ViewportGame(&'static str, bool),
    /// Waits until the window is fullscreen (`true`) or not. Passes at once when the
    /// viewports are turned off (F11 in a viewport needs one).
    Fullscreen(&'static str, bool),
    /// Waits until the model passes the check, a check on what viewport input did. Passes at
    /// once when the viewports are turned off.
    ViewportModel(&'static str, Check),
    /// Presses on the first element, moves onto the second (scrolled into view) in four steps
    /// a poll apart with the button held, and releases there.
    DragTo(&'static str, &'static str, &'static str),
    /// Clicks the element only when the viewports are on (undoing what viewport input did).
    ViewportClick(&'static str, &'static str),
    /// Drags the main viewport's gizmo by axis `usize`'s handle, `f32` pixels along it on
    /// screen (press, four moves, release). Passes at once when the viewports are turned off.
    ViewportGizmoDrag(&'static str, usize, f32),
    /// Presses and releases the right button on the element (a context menu).
    RightClick(&'static str, &'static str),
}

impl Step {
    fn what(&self) -> &'static str {
        match self {
            Step::Page(w, _)
            | Step::Click(w, _)
            | Step::ClickWith(w, _, _)
            | Step::DoubleClick(w, _)
            | Step::Type(w, _, _)
            | Step::Model(w, _)
            | Step::Reload(w)
            | Step::Screenshot(w)
            | Step::OnEveryPage(w, _)
            | Step::Drag(w, _, _)
            | Step::Key(w, _, _)
            | Step::Release(w)
            | Step::Disk(w, _)
            | Step::Viewport(w, _)
            | Step::ViewportMouse(w, ..)
            | Step::ViewportWheel(w, _)
            | Step::WindowKey(w, ..)
            | Step::Wait(w, _)
            | Step::Camera(w, _)
            | Step::ViewportClickAt(w, ..)
            | Step::ViewportGizmoDrag(w, ..)
            | Step::ViewportSelected(w, _)
            | Step::ViewportHoverAt(w, _)
            | Step::ViewportHovered(w, _)
            | Step::ViewportDebug(w, _)
            | Step::ViewportLines(w, _)
            | Step::ViewportGame(w, _)
            | Step::Fullscreen(w, _)
            | Step::ViewportModel(w, _)
            | Step::DragTo(w, ..)
            | Step::ViewportClick(w, _)
            | Step::RightClick(w, _) => w,
        }
    }
}

fn scenario() -> Vec<Step> {
    vec![
        Step::OnEveryPage("record mouse events and errors on every page", RECORDER),
        // Chromium drops input that comes before a page's first paint.
        Step::Page(
            "the UI has painted, said hello and lists the content's folders",
            r#"(() => {
                return performance.getEntriesByType("paint").some((p) => p.name === "first-contentful-paint")
                    && !!document.querySelector('[data-fe-id="folder:Maps"]');
            })()"#,
        ),
        Step::Page(
            "the recovery banner offers the crashed session's Meshes.fmap",
            r#"(document.querySelector('[data-fe-id="recovery"]')?.textContent ?? "").includes("Meshes.fmap")"#,
        ),
        Step::Click("recover it", "recovery:recover"),
        Step::Model(
            "Meshes.fmap is open with the recovered change, unsaved, as one undo step",
            |m, _| {
                let doc = open_doc(m, "Maps/Meshes.fmap")?;
                let notes = text_at(m, doc, "/notes");
                let dirty = m.is_dirty(doc).map_err(|e| e.to_string())?;
                if notes.as_deref() == Some(RECOVERED)
                    && dirty
                    && m.undo_label() == Some("Recover Meshes.fmap")
                {
                    Ok(())
                } else {
                    Err(format!(
                        "notes {notes:?} dirty {dirty} undo {:?}",
                        m.undo_label()
                    ))
                }
            },
        ),
        Step::Page(
            "the banner is gone",
            r#"!document.querySelector('[data-fe-id="recovery"]')"#,
        ),
        Step::Click("undo the recovery", "toolbar:undo"),
        Step::Model("undo brought back the file's version", |m, _| {
            let doc = open_doc(m, "Maps/Meshes.fmap")?;
            let dirty = m.is_dirty(doc).map_err(|e| e.to_string())?;
            let notes = text_at(m, doc, "/notes");
            (!dirty && notes.as_deref() != Some(RECOVERED))
                .then_some(())
                .ok_or_else(|| format!("notes {notes:?} dirty {dirty}"))
        }),
        // Another map than the one double-clicked next: two clicks on one file, however far
        // apart the steps are, may count as a double-click.
        Step::Click("open the Maps folder in Content", "folder:Maps"),
        // Rows fit the short Content panel of the test window; tiles are checked at the end.
        Step::Click("show Content as a list", "content:view-list"),
        Step::Page(
            "Content shows the maps",
            r#"!!document.querySelector('[data-fe-id="file:Maps/Boot.fmap"]')
                && (document.querySelector('[data-fe-id="content:path"]')?.textContent ?? "").includes("Maps")"#,
        ),
        Step::Click(
            "choose LocalShadows.fmap in Content",
            "file:Maps/LocalShadows.fmap",
        ),
        Step::Page(
            "Details offers to open the map",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "file"
                && document.querySelector('[data-fe-id="details:open"]')?.textContent === "Open as the level""#,
        ),
        Step::Model("choosing LocalShadows.fmap did not open it", |m, _| {
            if is_open(m, "Maps/LocalShadows.fmap") {
                Err("LocalShadows.fmap is open".into())
            } else {
                Ok(())
            }
        }),
        Step::DoubleClick("double-click Boot.fmap to open it", "file:Maps/Boot.fmap"),
        Step::Page(
            "Details shows the level, Boot.fmap",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "all""#,
        ),
        Step::Model("Boot.fmap is open in the model", |m, _| boot(m).map(|_| ())),
        Step::Type(
            "type a new tint into the inspector",
            "value:/settings/clear_color/0",
            "0.25",
        ),
        Step::Model("the edit reached the model", |m, _| {
            expect_tint(m, 0.25, true)
        }),
        // Dialogs in the page, not the system's: closing an unsaved map asks first.
        Step::Click(
            "close Boot.fmap from the Outliner, unsaved",
            "outliner:Boot.fmap:close",
        ),
        Step::Page(
            "a dialog asks, offering to save",
            r#"(document.querySelector('[data-fe-id="dialog"]')?.textContent ?? "").includes("Close Boot.fmap")
                && !!document.querySelector('[data-fe-id="dialog:save"]')
                && !!document.querySelector('[data-fe-id="dialog:discard"]')"#,
        ),
        Step::Click("cancel", "dialog:cancel"),
        Step::Model("Boot.fmap is still open with its change", |m, _| {
            expect_tint(m, 0.25, true)
        }),
        Step::WindowKey("ask the window to close", WM_CLOSE, 0),
        Step::Page(
            "the page asks about the unsaved Boot.fmap before the editor closes",
            r#"(() => {
                const d = document.querySelector('[data-fe-id="dialog"]')?.textContent ?? "";
                return d.includes("Close the editor") && d.includes("Boot.fmap");
            })()"#,
        ),
        Step::Click("stay open", "dialog:cancel"),
        Step::Page(
            "the dialog closed",
            r#"!document.querySelector('[data-fe-id="dialog"]')"#,
        ),
        Step::Model(
            "autosave keeps the unsaved tint, and nothing for the clean Meshes.fmap",
            |_, content| {
                let dir = content.join("../Saved/Editor/Autosave");
                let found = fe_editor_model::recoverable(&dir).map_err(|e| e.to_string())?;
                let names: Vec<String> = found
                    .iter()
                    .map(|r| {
                        r.file
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                let copy = found
                    .first()
                    .map(|r| std::fs::read_to_string(&r.copy).unwrap_or_default())
                    .unwrap_or_default();
                if names == ["Boot.fmap"] && copy.contains("0.25") {
                    Ok(())
                } else {
                    Err(format!("autosaved {names:?}"))
                }
            },
        ),
        Step::Page(
            "the map's row in the Outliner shows unsaved changes",
            r#"!!document.querySelector('[data-fe-id="outliner:Boot.fmap:map"][data-fe-dirty="true"]')"#,
        ),
        Step::Reload("reload the UI"),
        Step::Page(
            "after the reload the map's row still shows unsaved changes",
            r#"!!document.querySelector('[data-fe-id="outliner:Boot.fmap:map"][data-fe-dirty="true"]')"#,
        ),
        Step::Page(
            "after the reload the UI shows the edit again",
            r#"document.querySelector('[data-fe-id="value:/settings/clear_color/0"]')?.value === "0.25""#,
        ),
        Step::Click("click Undo", "toolbar:undo"),
        Step::Model(
            "undo restored the value and the document is clean",
            |m, content| {
                let disk = MapSource::load(&content.join(BOOT)).map_err(|e| e.to_string())?;
                expect_tint(m, disk.settings.clear_color[0], false)
            },
        ),
        Step::Page(
            "the inspector shows the restored value",
            r#"document.querySelector('[data-fe-id="value:/settings/clear_color/0"]')?.value === "0.05""#,
        ),
        Step::Click("click Redo", "toolbar:redo"),
        Step::Model("redo applied the edit again", |m, _| {
            expect_tint(m, 0.25, true)
        }),
        Step::Click("click Save", "toolbar:save"),
        Step::Model(
            "the file on disk has the edit, as the cooker reads it",
            |m, content| {
                expect_tint(m, 0.25, false)?;
                let disk = MapSource::load(&content.join(BOOT)).map_err(|e| e.to_string())?;
                match disk.settings.clear_color[0] {
                    0.25 => Ok(()),
                    v => Err(format!("the saved tint is {v}")),
                }
            },
        ),
        Step::Page(
            "the status bar says it saved",
            r#"document.querySelector('[data-fe-id="status:notice"]')?.textContent === "Saved Boot.fmap""#,
        ),
        // A drag previews into the model as one undo step; Escape takes it back.
        Step::Drag(
            "drag the red channel to the right",
            "value:/settings/clear_color/0",
            40,
        ),
        Step::Model(
            "the drag's previews reach the model",
            |m, _| match expect_tint(m, 0.25, false) {
                Ok(()) => Err("the tint has not moved".into()),
                Err(_) if m.is_dirty(boot(m)?).map_err(|e| e.to_string())? => Ok(()),
                Err(why) => Err(why),
            },
        ),
        Step::Key("press Escape during the drag", "Escape", 27),
        Step::Release("release the mouse"),
        Step::Model(
            "Escape restored the tint and the document is clean again",
            |m, _| expect_tint(m, 0.25, false),
        ),
        Step::Type(
            "type a schema version the cooker refuses",
            "value:/schema_version",
            "99",
        ),
        Step::Page(
            "the status bar shows the refusal and the field its old value",
            r#"(() => {
                const notice = document.querySelector('[data-fe-id="status:notice"]');
                const field = document.querySelector('[data-fe-id="value:/schema_version"]');
                return notice?.classList.contains("error") === true && field?.value === "2";
            })()"#,
        ),
        Step::Model("the refused edit changed nothing", |m, _| {
            let doc = boot(m)?;
            let version = m
                .get(doc, "/schema_version")
                .map_err(|e| e.to_string())?
                .and_then(|n| n.as_u64());
            match (version, m.is_dirty(doc)) {
                (Some(2), Ok(false)) => Ok(()),
                other => Err(format!("schema_version and dirty: {other:?}")),
            }
        }),
        Step::Click("show the Output Log (a tab beside Content)", "panel:log"),
        Step::Page(
            "the output log has the refusal",
            r#"!!document.querySelector('[data-fe-id="log"] .log-line.error')"#,
        ),
        Step::Click("open the Window menu", "menubar:window"),
        Step::Click("reset the layout from it", "menu:window:reset-layout"),
        Step::Page(
            "after the reset the fixed panels are docked and Details shows the map",
            r#"(() => ["viewport", "outliner", "details", "content", "log"].every((id) => document.querySelector(`[data-fe-id="panel:${id}"]`))
                && !!document.querySelector('[data-fe-id="outliner:Boot.fmap:map"]')
                && !!document.querySelector('[data-fe-id="value:/settings/clear_color/0"]'))()"#,
        ),
        Step::Type("search the properties", "inspector:search", "clear"),
        Step::Page(
            "the search keeps the clear colour and hides the rest",
            r#"!!document.querySelector('[data-fe-id="value:/settings/clear_color/0"]')
                && !document.querySelector('[data-fe-id="value:/name"]')"#,
        ),
        Step::DoubleClick(
            "open ImportedScene.fmap, a map that places scenes",
            "file:Maps/ImportedScene.fmap",
        ),
        Step::Page(
            "the Outliner names the helmet placement by its scene; Details counts the placements",
            r#"(document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:/settings/scenes/1"]')?.textContent ?? "").includes("Helmet")
                && (document.querySelector('[data-fe-id="summary:/settings/scenes"]')?.textContent ?? "").includes("3 items")
                && !document.querySelector('[data-fe-id="value:/settings/scenes/1/scene"]')"#,
        ),
        Step::Page(
            "the viewport shows ImportedScene.fmap",
            r#"document.querySelector('[data-fe-id="viewport:main"]')?.dataset.feMap === "ImportedScene.fmap""#,
        ),
        Step::Viewport(
            "the viewport rendered ImportedScene.fmap (a picture, not one colour)",
            "Maps/ImportedScene.fmap",
        ),
        Step::Page(
            "the viewport is a hole in the page once it has a picture",
            r#"(() => {
                const v = document.querySelector('[data-fe-id="viewport:main"]');
                return v?.dataset.feRenderer !== "ready" || v.classList.contains("live");
            })()"#,
        ),
        // Camera controls, through the host's input routing.
        Step::Camera("the viewport's camera frames the map", |now, _, framing| {
            same_camera(now, framing)
        }),
        Step::ViewportMouse(
            "press the right button in the viewport",
            WM_RBUTTONDOWN,
            MK_RBUTTON,
            0,
            0,
        ),
        Step::ViewportMouse("drag 60 px right", WM_MOUSEMOVE, MK_RBUTTON, 60, 0),
        Step::ViewportMouse("release the right button", WM_RBUTTONUP, 0, 60, 0),
        Step::Camera(
            "looking turned the camera where it stands",
            |now, before, _| {
                if now.position.distance(before.position) > 1e-3 {
                    return Err(format!(
                        "it moved from {} to {}",
                        before.position, now.position
                    ));
                }
                if now.target.distance(before.target) < 1e-3 {
                    return Err("it did not turn".into());
                }
                Ok(())
            },
        ),
        Step::WindowKey("press F", WM_KEYDOWN, b'F' as u16),
        Step::WindowKey("release F", WM_KEYUP, b'F' as u16),
        Step::Camera("F framed the map again", |now, _, framing| {
            same_camera(now, framing)
        }),
        Step::ViewportWheel("turn the wheel two notches towards the scene", 2),
        Step::Camera("the wheel moved closer to the target", |now, before, _| {
            let (d0, d1) = (
                before.position.distance(before.target),
                now.position.distance(now.target),
            );
            if now.target.distance(before.target) > 1e-3 || d1 > d0 * 0.8 {
                return Err(format!(
                    "distance {d0} -> {d1}, target {} -> {}",
                    before.target, now.target
                ));
            }
            Ok(())
        }),
        Step::ViewportMouse("press the middle button", WM_MBUTTONDOWN, MK_MBUTTON, 0, 0),
        Step::ViewportMouse(
            "drag 40 px left and 30 px down",
            WM_MOUSEMOVE,
            MK_MBUTTON,
            -40,
            30,
        ),
        Step::ViewportMouse("release the middle button", WM_MBUTTONUP, 0, -40, 30),
        Step::Camera(
            "panning moved camera and target together",
            |now, before, _| {
                let moved = now.target - before.target;
                if moved.length() < 1e-3 || (now.position - before.position - moved).length() > 1e-3
                {
                    return Err(format!(
                        "target moved {moved}, camera {}",
                        now.position - before.position
                    ));
                }
                Ok(())
            },
        ),
        Step::ViewportMouse(
            "press the right button again",
            WM_RBUTTONDOWN,
            MK_RBUTTON,
            0,
            0,
        ),
        Step::WindowKey("hold W", WM_KEYDOWN, b'W' as u16),
        Step::Wait("fly for a moment", 300),
        Step::WindowKey("let go of W", WM_KEYUP, b'W' as u16),
        Step::ViewportMouse("release the right button", WM_RBUTTONUP, 0, 0, 0),
        Step::Camera("W flew forward, looking the same way", |now, before, _| {
            let forward = (before.target - before.position).normalize();
            let moved = now.position - before.position;
            if moved.dot(forward) <= 1e-3 || (moved - forward * moved.dot(forward)).length() > 1e-3
            {
                return Err(format!("moved {moved} looking along {forward}"));
            }
            Ok(())
        }),
        // Selection: clicks in the viewport pick placements, as clicks in the Outliner do.
        Step::WindowKey("press F", WM_KEYDOWN, b'F' as u16),
        Step::WindowKey("release F", WM_KEYUP, b'F' as u16),
        Step::Camera("F framed the map", |now, _, framing| {
            same_camera(now, framing)
        }),
        Step::ViewportHoverAt("move the mouse over the helmet", HELMET_AT),
        Step::ViewportHovered("the helmet's placement is hovered", Some(1)),
        Step::Model("hovering selected no placement", |m, _| {
            let placements: Vec<String> = m
                .selection()
                .iter()
                .map(|i| i.path.to_string())
                .filter(|p| p.starts_with("/settings/scenes"))
                .collect();
            if placements.is_empty() {
                Ok(())
            } else {
                Err(format!("selected {placements:?}"))
            }
        }),
        Step::ViewportMouse("the mouse leaves the window", WM_MOUSELEAVE, 0, 0, 0),
        Step::ViewportHovered("nothing is hovered", None),
        // Q: the select tool, no gizmo (its handles would take clicks near the selection).
        Step::WindowKey("press Q in the viewport", WM_KEYDOWN, b'Q' as u16),
        Step::WindowKey("release Q", WM_KEYUP, b'Q' as u16),
        Step::Page(
            "the toolbar shows the select tool",
            r#"(() => {
                const v = document.querySelector('[data-fe-id="viewport:main"]');
                if (v?.dataset.feRenderer !== "ready") return true;
                return document.querySelector('[data-fe-id="viewport:tool:select"]')?.getAttribute("aria-pressed") === "true";
            })()"#,
        ),
        Step::ViewportClickAt("click the helmet in the viewport", HELMET_AT, 0),
        Step::ViewportSelected("the click selected the helmet's placement", &[SCENE[1]]),
        Step::Page(
            "the Outliner and Details show the helmet's placement",
            r#"(() => {
                const v = document.querySelector('[data-fe-id="viewport:main"]');
                if (v?.dataset.feRenderer !== "ready") return true;
                const row = document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:/settings/scenes/1"]');
                return row?.getAttribute("aria-selected") === "true"
                    && document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "selection"
                    && !!document.querySelector('[data-fe-id="value:/settings/scenes/1/scene"]')
                    && !document.querySelector('[data-fe-id="value:/settings/scenes/2/scene"]');
            })()"#,
        ),
        Step::ViewportClickAt("Ctrl+click the suit to add it", SUIT_AT, MK_CONTROL),
        Step::ViewportSelected("helmet and suit are selected", &[SCENE[1], SCENE[2]]),
        Step::ViewportClickAt(
            "Ctrl+click the helmet to take it out",
            HELMET_AT,
            MK_CONTROL,
        ),
        Step::ViewportSelected("the suit alone is selected", &[SCENE[2]]),
        // The transform gizmo (W: the move tool): a drag of its x arrow moves the suit along
        // x, one undo step.
        Step::WindowKey("press W in the viewport", WM_KEYDOWN, b'W' as u16),
        Step::WindowKey("release W", WM_KEYUP, b'W' as u16),
        Step::Page(
            "the toolbar shows the move tool",
            r#"(() => {
                const v = document.querySelector('[data-fe-id="viewport:main"]');
                if (v?.dataset.feRenderer !== "ready") return true;
                return document.querySelector('[data-fe-id="viewport:tool:move"]')?.getAttribute("aria-pressed") === "true";
            })()"#,
        ),
        Step::ViewportGizmoDrag("drag the move gizmo's x arrow 60 px", 0, 60.0),
        Step::ViewportModel("the suit moved along x alone, as one Move", |m, _| {
            let t = placement_translation(m, SCENE[2])?;
            if t[0] > 1.6 + 0.05
                && (t[1] - 1.5).abs() < 1e-4
                && t[2].abs() < 1e-4
                && m.undo_label() == Some("Move")
            {
                Ok(())
            } else {
                Err(format!("translation {t:?}, undo {:?}", m.undo_label()))
            }
        }),
        Step::WindowKey("press E", WM_KEYDOWN, b'E' as u16),
        Step::WindowKey("release E", WM_KEYUP, b'E' as u16),
        Step::Page(
            "the toolbar shows the rotate tool",
            r#"(() => {
                const v = document.querySelector('[data-fe-id="viewport:main"]');
                if (v?.dataset.feRenderer !== "ready") return true;
                return document.querySelector('[data-fe-id="viewport:tool:rotate"]')?.getAttribute("aria-pressed") === "true";
            })()"#,
        ),
        Step::WindowKey("press Q", WM_KEYDOWN, b'Q' as u16),
        Step::WindowKey("release Q", WM_KEYUP, b'Q' as u16),
        Step::Page(
            "the select tool again",
            r#"(() => {
                const v = document.querySelector('[data-fe-id="viewport:main"]');
                if (v?.dataset.feRenderer !== "ready") return true;
                return document.querySelector('[data-fe-id="viewport:tool:select"]')?.getAttribute("aria-pressed") === "true";
            })()"#,
        ),
        // G: game view, the picture without the editor's lines, gizmo and outlines.
        Step::WindowKey("press G in the viewport", WM_KEYDOWN, b'G' as u16),
        Step::WindowKey("release G", WM_KEYUP, b'G' as u16),
        Step::ViewportGame("game view: no lines and no outlines", true),
        Step::Page(
            "the toolbar shows game view and the gizmo bar is gone",
            r#"(() => {
                const v = document.querySelector('[data-fe-id="viewport:main"]');
                if (v?.dataset.feRenderer !== "ready") return true;
                return document.querySelector('[data-fe-id="viewport:game-view"]')?.getAttribute("aria-pressed") === "true"
                    && !document.querySelector('[data-fe-id="viewport:gizmo-bar"]');
            })()"#,
        ),
        Step::WindowKey("press G again", WM_KEYDOWN, b'G' as u16),
        Step::WindowKey("release G again", WM_KEYUP, b'G' as u16),
        Step::ViewportGame("the editor's lines and outlines are back", false),
        // F11: the viewport fills the window and the window its monitor; F11 on the page too.
        Step::WindowKey("press F11 in the viewport", WM_KEYDOWN, 0x7A),
        Step::WindowKey("release F11", WM_KEYUP, 0x7A),
        Step::Fullscreen("the window is fullscreen", true),
        Step::Page(
            "the viewport fills the page",
            r#"(() => {
                const v = document.querySelector('[data-fe-id="viewport:main"]');
                if (v?.dataset.feRenderer !== "ready") return true;
                const r = v.getBoundingClientRect();
                return document.body.classList.contains("fe-viewport-full")
                    && r.left === 0 && r.top === 0
                    && Math.abs(r.width - innerWidth) < 1 && Math.abs(r.height - innerHeight) < 1;
            })()"#,
        ),
        Step::WindowKey("press F11 in the viewport again", WM_KEYDOWN, 0x7A),
        Step::WindowKey("release F11 again", WM_KEYUP, 0x7A),
        Step::Fullscreen("the window is back", false),
        Step::Page(
            "the page is back",
            r#"!document.body.classList.contains("fe-viewport-full")"#,
        ),
        Step::Key("press F11 on the page", "F11", 0x7A),
        Step::Fullscreen("fullscreen from the page too", true),
        Step::Key("press F11 on the page again", "F11", 0x7A),
        Step::Fullscreen("and back", false),
        Step::ViewportClick("undo the move", "toolbar:undo"),
        Step::ViewportModel("one undo put the suit back", |m, _| {
            let t = placement_translation(m, SCENE[2])?;
            if (t[0] - 1.6).abs() < 1e-4 && (t[1] - 1.5).abs() < 1e-4 && t[2].abs() < 1e-4 {
                Ok(())
            } else {
                Err(format!("translation {t:?}"))
            }
        }),
        // The Outliner's columns, folders, rename, filter and search; Delete and Duplicate.
        // Every edit is undone at the end, and the suit selected again for F.
        Step::Click(
            "lock the helmet in the Outliner",
            "outliner:ImportedScene.fmap:/settings/scenes/1:lock",
        ),
        Step::Model("the helmet's placement is locked", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/settings/scenes/1/editor",
                Some(r#"{"locked":true}"#),
            )
        }),
        Step::ViewportHoverAt("move the mouse over the locked helmet", HELMET_AT),
        Step::ViewportHovered("a locked placement is not hovered", None),
        Step::ViewportClickAt("click the locked helmet", HELMET_AT, 0),
        Step::ViewportSelected("the click changed nothing", &[SCENE[2]]),
        Step::Click(
            "unlock the helmet",
            "outliner:ImportedScene.fmap:/settings/scenes/1:lock",
        ),
        Step::Model("the helmet's editor section is gone again", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/settings/scenes/1/editor",
                None,
            )
        }),
        Step::Click("open the Outliner's Add menu", "outliner:add"),
        Step::Page(
            "it offers the scenes, the lights and a folder",
            r#"!!document.querySelector('[data-fe-id="outliner:add:menu:scene"]')
                && !!document.querySelector('[data-fe-id="outliner:add:menu:spot-light"]')
                && !!document.querySelector('[data-fe-id="outliner:add:menu:folder"]')"#,
        ),
        Step::Click("add a folder", "outliner:add:menu:folder"),
        Step::Type(
            "name the new folder Set",
            "outliner:ImportedScene.fmap:folder:New Folder:rename",
            "Set",
        ),
        Step::Model("the map lists the folder Set", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/editor",
                Some(r#"{"folders":["Set"]}"#),
            )
        }),
        Step::DragTo(
            "drag the suit (selected) onto the folder",
            "outliner:ImportedScene.fmap:/settings/scenes/2",
            "outliner:ImportedScene.fmap:folder:Set",
        ),
        Step::Model("the suit is in Set", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/settings/scenes/2/editor",
                Some(r#"{"folder":"Set"}"#),
            )
        }),
        Step::DragTo(
            "drag the stage onto the folder",
            "outliner:ImportedScene.fmap:/settings/scenes/0",
            "outliner:ImportedScene.fmap:folder:Set",
        ),
        Step::Model("the stage is in Set too", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/settings/scenes/0/editor",
                Some(r#"{"folder":"Set"}"#),
            )
        }),
        Step::Click(
            "hide the folder Set",
            "outliner:ImportedScene.fmap:folder:Set:visibility",
        ),
        Step::Model("the stage and the suit are hidden", |m, _| {
            for scene in [SCENE[0], SCENE[2]] {
                expect_json(
                    m,
                    "Maps/ImportedScene.fmap",
                    &format!("{scene}/editor"),
                    Some(r#"{"folder":"Set","hidden":true}"#),
                )?;
            }
            Ok(())
        }),
        Step::ViewportHoverAt("move the mouse over the helmet", HELMET_AT),
        Step::ViewportHovered("the helmet is still drawn", Some(1)),
        Step::ViewportHoverAt("move the mouse to where the suit stood", SUIT_AT),
        Step::ViewportHovered("hidden, the suit and the stage are not drawn", None),
        Step::Click("open the Outliner's Filter", "outliner:filter"),
        Step::Click("leave placed scenes out", "outliner:filter:menu:scenes"),
        Step::Page(
            "the Outliner shows no placements, the System folder still",
            r#"!document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:/settings/scenes/1"]')
                && !!document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:system"]')
                && (document.querySelector('[data-fe-id="outliner:filter"]')?.textContent ?? "").includes("Filter (2)")"#,
        ),
        Step::Click("put placed scenes back", "outliner:filter:menu:scenes"),
        Step::Click("close the Filter menu", "outliner:filter"),
        Step::Type("search the Outliner for helm", "outliner:search", "helm"),
        Step::Page(
            "the search keeps the helmet and drops the suit and the System folder",
            r#"!!document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:/settings/scenes/1"]')
                && !document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:/settings/scenes/2"]')
                && !document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:system"]')"#,
        ),
        Step::Key("press Escape in the search box", "Escape", 27),
        Step::Page(
            "the search is cleared",
            r#"document.querySelector('[data-fe-id="outliner:search"]')?.value === ""
                && !!document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:/settings/scenes/2"]')"#,
        ),
        Step::DoubleClick(
            "double-click the helmet in the Outliner",
            "outliner:ImportedScene.fmap:/settings/scenes/1",
        ),
        Step::Type(
            "rename it Hero",
            "outliner:ImportedScene.fmap:/settings/scenes/1:rename",
            "Hero",
        ),
        Step::Model("the helmet's placement is named Hero", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/settings/scenes/1/editor",
                Some(r#"{"name":"Hero"}"#),
            )?;
            expect_selected(m, &[SCENE[1]])
        }),
        Step::Page(
            "the Outliner shows the name",
            r#"(document.querySelector('[data-fe-id="outliner:ImportedScene.fmap:/settings/scenes/1"]')?.textContent ?? "").includes("Hero")"#,
        ),
        Step::Click("open the Edit menu", "menubar:edit"),
        Step::Click("duplicate from the Edit menu", "menu:edit:duplicate"),
        Step::Model("a copy named Hero follows, selected", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/settings/scenes/3/editor",
                Some(r#"{"name":"Hero"}"#),
            )?;
            expect_selected(m, &["/settings/scenes/3"])
        }),
        Step::Key("press Delete", "Delete", 46),
        Step::Model(
            "Delete removed the copy and cleared the selection",
            |m, _| {
                expect_json(m, "Maps/ImportedScene.fmap", "/settings/scenes/3", None)?;
                expect_selected(m, &[])
            },
        ),
        // Cut and paste (undone at once, so the undo count below holds).
        Step::Click(
            "select the helmet in the Outliner",
            "outliner:ImportedScene.fmap:/settings/scenes/1",
        ),
        Step::Click("open the Edit menu", "menubar:edit"),
        Step::Click("cut from the Edit menu", "menu:edit:cut"),
        Step::Model(
            "the cut took the helmet out: the suit follows the stage",
            |m, _| {
                expect_json(
                    m,
                    "Maps/ImportedScene.fmap",
                    "/settings/scenes/1/scene",
                    Some(&format!("\"{SUIT}\"")),
                )?;
                expect_json(m, "Maps/ImportedScene.fmap", "/settings/scenes/2", None)
            },
        ),
        Step::Click("open the Edit menu", "menubar:edit"),
        Step::Click("paste from the Edit menu", "menu:edit:paste"),
        Step::Model(
            "the paste put Hero back after the suit, selected",
            |m, _| {
                expect_json(
                    m,
                    "Maps/ImportedScene.fmap",
                    "/settings/scenes/2/editor",
                    Some(r#"{"name":"Hero"}"#),
                )?;
                expect_selected(m, &["/settings/scenes/2"])
            },
        ),
        Step::Click("undo the paste", "toolbar:undo"),
        Step::Click("undo the cut", "toolbar:undo"),
        Step::Model("the helmet is back in its place", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/settings/scenes/1/editor",
                Some(r#"{"name":"Hero"}"#),
            )?;
            expect_json(m, "Maps/ImportedScene.fmap", "/settings/scenes/3", None)
        }),
        Step::ViewportClickAt("click the helmet in the viewport", HELMET_AT, 0),
        Step::ViewportSelected("the helmet is selected", &[SCENE[1]]),
        Step::WindowKey("press Delete in the viewport", WM_KEYDOWN, 0x2E),
        Step::WindowKey("release Delete", WM_KEYUP, 0x2E),
        Step::ViewportModel(
            "the viewport passed Delete on: the helmet's placement is gone",
            |m, _| {
                expect_json(
                    m,
                    "Maps/ImportedScene.fmap",
                    "/settings/scenes/1/scene",
                    Some(&format!("\"{SUIT}\"")),
                )?;
                expect_json(m, "Maps/ImportedScene.fmap", "/settings/scenes/2", None)
            },
        ),
        Step::ViewportClick("undo the viewport's Delete", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Click("undo", "toolbar:undo"),
        Step::Model(
            "nine undos took back the Outliner's edits but the first",
            |m, _| {
                expect_json(
                    m,
                    "Maps/ImportedScene.fmap",
                    "/settings/scenes/1/editor",
                    Some(r#"{"locked":true}"#),
                )
            },
        ),
        Step::Click("undo the lock", "toolbar:undo"),
        Step::Model("ImportedScene.fmap is as it was", |m, _| {
            expect_imported_clean(m)
        }),
        // A material override on a placement (D-031): the stage's stone as RedGlossy.fmi.
        Step::Click(
            "select the stage in the Outliner",
            "outliner:ImportedScene.fmap:/settings/scenes/0",
        ),
        Step::Click(
            "add a material override in the inspector",
            "add:/settings/scenes/0/materials",
        ),
        Step::Click(
            "open the overridden material's list",
            "value:/settings/scenes/0/materials/0/from",
        ),
        Step::Click(
            "pick the stage's stone",
            "value:/settings/scenes/0/materials/0/from:choice:Imported/Stage/Materials/Stone.fmat",
        ),
        Step::Click(
            "open the replacement's list",
            "value:/settings/scenes/0/materials/0/to",
        ),
        Step::Page(
            "the list offers the engine's material library too",
            r#"!!document.querySelector('[data-fe-id="value:/settings/scenes/0/materials/0/to:choice:Engine/Materials/Library/Gold.fmat"]')"#,
        ),
        Step::Click(
            "pick RedGlossy",
            "value:/settings/scenes/0/materials/0/to:choice:Materials/RedGlossy.fmi",
        ),
        Step::Model("the placement overrides the stone", |m, _| {
            expect_json(
                m,
                "Maps/ImportedScene.fmap",
                "/settings/scenes/0/materials",
                Some(&format!(
                    r#"[{{"from":"{STAGE_STONE}","to":"{RED_GLOSSY}"}}]"#
                )),
            )
        }),
        Step::Click("undo the replacement", "toolbar:undo"),
        Step::Click("undo the overridden material", "toolbar:undo"),
        Step::Click("undo the new override", "toolbar:undo"),
        Step::Model("ImportedScene.fmap is as it was again", |m, _| {
            expect_imported_clean(m)
        }),
        Step::ViewportClickAt("click the suit", SUIT_AT, 0),
        Step::ViewportSelected("the suit alone is selected again", &[SCENE[2]]),
        Step::WindowKey("press F", WM_KEYDOWN, b'F' as u16),
        Step::WindowKey("release F", WM_KEYUP, b'F' as u16),
        Step::Camera(
            "F framed the suit, looking the same way",
            |now, before, _| {
                let suit = Vec3::from(SUIT_AT);
                let (d0, d1) = (
                    before.position.distance(before.target),
                    now.position.distance(now.target),
                );
                let (f0, f1) = (
                    (before.target - before.position).normalize(),
                    (now.target - now.position).normalize(),
                );
                if now.target.distance(suit) > 1.0 || d1 > d0 * 0.6 || f0.dot(f1) < 0.999 {
                    return Err(format!(
                        "looking at {} from {d1} (was {d0}), along {f1} (was {f0})",
                        now.target
                    ));
                }
                Ok(())
            },
        ),
        Step::Viewport(
            "the viewport shows the suit outlined",
            "Maps/ImportedScene.fmap",
        ),
        Step::Click("open the Imported folder in Content", "folder:Imported"),
        Step::Click(
            "choose Helmet.fscene in Content",
            "file:Imported/Helmet.fscene",
        ),
        Step::Model("choosing Helmet.fscene opened it in the model", |m, _| {
            is_open(m, "Imported/Helmet.fscene")
                .then_some(())
                .ok_or_else(|| "Helmet.fscene is not open".to_owned())
        }),
        Step::Page(
            "Details shows Helmet.fscene's properties, and it has no tab",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "file"
                && !!document.querySelector('[data-fe-id="details"] [data-fe-id="inspector"]')
                && document.querySelector('[data-fe-id="details:open"]')?.textContent === "Open in a tab"
                && ![...document.querySelectorAll('.dock-tab-title')].some((t) => t.textContent === "Helmet.fscene")"#,
        ),
        Step::Click(
            "click the map in the Outliner",
            "outliner:ImportedScene.fmap:map",
        ),
        Step::Model("choosing the map cleared the selection", |m, _| {
            expect_selected(m, &[])
        }),
        Step::Model(
            "Helmet.fscene, open for Details alone and unchanged, closed again",
            |m, _| {
                (!is_open(m, "Imported/Helmet.fscene"))
                    .then_some(())
                    .ok_or_else(|| "Helmet.fscene is still open".to_owned())
            },
        ),
        Step::Page(
            "Details shows the map's settings, not its placements",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "all"
                && !!document.querySelector('[data-fe-id="summary:/settings/scenes"]')
                && !document.querySelector('[data-fe-id="value:/settings/scenes/1/scene"]')"#,
        ),
        Step::Click(
            "choose the helmet's placement in the Outliner",
            "outliner:ImportedScene.fmap:/settings/scenes/1",
        ),
        Step::Click("open the scene picker", PLACED),
        Step::Page(
            "the picker lists the scenes and nothing else",
            r#"(() => {
                const names = [...document.querySelectorAll('.fe-asset-choice')].map((e) => e.dataset.feId ?? "");
                return names.some((n) => n.endsWith(":choice:Imported/Suit.fscene"))
                    && names.every((n) => n.endsWith(".fscene"));
            })()"#,
        ),
        Step::Screenshot("screenshot"),
        Step::Click(
            "choose the suit",
            "value:/settings/scenes/1/scene:choice:Imported/Suit.fscene",
        ),
        Step::Model("the placement holds the suit's GUID", |m, _| {
            expect_placed(m, SUIT, true)
        }),
        Step::Page(
            "the field shows the suit and the picker closed",
            r#"(document.querySelector('[data-fe-id="value:/settings/scenes/1/scene"]')?.textContent ?? "").includes("Suit")
                && !document.querySelector('.fe-asset-popup')"#,
        ),
        Step::Click("open the Edit menu", "menubar:edit"),
        Step::Page(
            "it offers to undo the scene change, with its shortcut",
            r#"(() => {
                const undo = document.querySelector('[data-fe-id="menu:edit:undo"]');
                return !!undo && !undo.disabled && undo.textContent.includes("Ctrl+Z");
            })()"#,
        ),
        Step::Click("undo from the Edit menu", "menu:edit:undo"),
        Step::Model("undo put the helmet back", |m, _| {
            expect_placed(m, HELMET, false)
        }),
        Step::Click(
            "open the placed scene from its field",
            "value:/settings/scenes/1/scene:open",
        ),
        Step::Model("Helmet.fscene is open", |m, _| {
            is_open(m, "Imported/Helmet.fscene")
                .then_some(())
                .ok_or_else(|| "Helmet.fscene is not open".to_owned())
        }),
        Step::Page(
            "opened on purpose, Helmet.fscene has a tab",
            r#"[...document.querySelectorAll('.dock-tab-title')].some((t) => t.textContent === "Helmet.fscene")"#,
        ),
        // The tab shares the viewport's group, and dockview hides the viewport under it with
        // `visibility: hidden`, which keeps its box: placed there, the hidden viewport took
        // every click and wheel over the document's inspector.
        Step::Page(
            "the viewport hidden under Helmet.fscene's tab has no place",
            r#"(() => {
                const hole = document.querySelector('[data-fe-id="viewport:main"]');
                return !!hole && !hole.checkVisibility({ visibilityProperty: true })
                    && !!document.querySelector('[data-fe-id="value:/name"]');
            })()"#,
        ),
        Step::Click("click the scene's name in its tab", "value:/name"),
        Step::Page(
            "the click reached the page: the name field has the focus",
            r#"document.activeElement?.dataset.feId === "value:/name""#,
        ),
        Step::Click("back to the Maps folder", "folder:Maps"),
        Step::DoubleClick(
            "open LocalShadows.fmap, a map with spot lights",
            "file:Maps/LocalShadows.fmap",
        ),
        Step::Click(
            "choose the first spot in the Outliner",
            "outliner:LocalShadows.fmap:/settings/lighting/lights/0",
        ),
        Step::Page(
            "the spot's direction reads as azimuth 0 and elevation -59.35",
            r#"(() => {
                const az = document.querySelector('[data-fe-id="value:/settings/lighting/lights/0/spot/direction:azimuth"]');
                const el = document.querySelector('[data-fe-id="value:/settings/lighting/lights/0/spot/direction:elevation"]');
                return az?.value === "0.0" && el?.value === "-59.35"
                    && !!document.querySelector('[data-fe-id="value:/settings/lighting/lights/0/spot/direction:gizmo"]');
            })()"#,
        ),
        Step::Type(
            "type an elevation of -90",
            "value:/settings/lighting/lights/0/spot/direction:elevation",
            "-90",
        ),
        Step::Model("the spot points straight down", |m, _| {
            expect_spot(m, [0.0, -1.0, 0.0], true)
        }),
        Step::Drag(
            "drag the gizmo half its radius towards +X",
            "value:/settings/lighting/lights/0/spot/direction:gizmo",
            12,
        ),
        Step::Model(
            "the drag previews in the model, still below the horizon",
            |m, _| expect_spot(m, [0.5, -0.866, 0.0], true),
        ),
        Step::Release("release the gizmo"),
        Step::Page(
            "the angles follow the drag",
            r#"document.querySelector('[data-fe-id="value:/settings/lighting/lights/0/spot/direction:azimuth"]')?.value === "90.0""#,
        ),
        Step::Click("click Undo", "toolbar:undo"),
        Step::Model("undo took back the whole drag", |m, _| {
            expect_spot(m, [0.0, -1.0, 0.0], true)
        }),
        Step::Click(
            "choose the first spot in the Outliner again (typing selected its direction)",
            "outliner:LocalShadows.fmap:/settings/lighting/lights/0",
        ),
        Step::ClickWith(
            "Ctrl+click the second spot in the Outliner to add it",
            "outliner:LocalShadows.fmap:/settings/lighting/lights/1",
            MK_CONTROL,
        ),
        Step::Model("both spots are selected", |m, _| {
            expect_selected(m, &[LIGHT[0], LIGHT[1]])
        }),
        Step::Page(
            "the Selection block shows their shared lumens, and red as mixed but green as one",
            r#"(() => {
                const v = (id) => document.querySelector(`[data-fe-id="${id}"]`);
                return Number(v("multi:lumens")?.value) === 3000
                    && v("multi:color/0")?.placeholder === "Mixed" && v("multi:color/0")?.value === ""
                    && v("multi:color/1")?.value === "0.85"
                    && document.querySelector('[data-fe-id="multi"]')?.textContent.includes("2 × LightSource");
            })()"#,
        ),
        Step::Type("type 1200 lumens for both", "multi:lumens", "1200"),
        Step::Model("both spots have 1200 lumens", |m, _| {
            expect_lights(m, "lumens", &[Some(1200.0), Some(1200.0), Some(250.0)])
        }),
        Step::Type("type a red of 0.5 for both", "multi:color/0", "0.5"),
        Step::Model("both reds changed, each blue kept", |m, _| {
            expect_lights(m, "color/0", &[Some(0.5), Some(0.5), Some(1.0)])?;
            expect_lights(m, "color/2", &[Some(0.7), Some(1.0), Some(0.3)])
        }),
        Step::Click("click Undo", "toolbar:undo"),
        Step::Model("one undo took back both reds", |m, _| {
            expect_lights(m, "color/0", &[Some(1.0), Some(0.7), Some(1.0)])?;
            expect_lights(m, "lumens", &[Some(1200.0), Some(1200.0), Some(250.0)])
        }),
        Step::Click("click Undo", "toolbar:undo"),
        Step::Model("the next undo took back both lumens", |m, _| {
            expect_lights(m, "lumens", &[Some(3000.0), Some(3000.0), Some(250.0)])
        }),
        Step::ClickWith(
            "Shift+click the point light in the Outliner: the run from the second spot",
            "outliner:LocalShadows.fmap:/settings/lighting/lights/2",
            MK_SHIFT,
        ),
        Step::Model(
            "the second spot and the point light are selected",
            |m, _| expect_selected(m, &[LIGHT[1], LIGHT[2]]),
        ),
        Step::Click(
            "click the first spot light in the Outliner",
            "outliner:LocalShadows.fmap:/settings/lighting/lights/0",
        ),
        Step::Model("the Outliner selected it alone", |m, _| {
            expect_selected(m, &[LIGHT[0]])
        }),
        Step::Page(
            "Details shows that light's fields and nothing else",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "selection"
                && !!document.querySelector('[data-fe-id="value:/settings/lighting/lights/0/lumens"]')
                && !document.querySelector('[data-fe-id="value:/settings/lighting/lights/1/lumens"]')
                && !document.querySelector('[data-fe-id="value:/settings/clear_color/0"]')"#,
        ),
        Step::Click(
            "click Sun in the Outliner",
            "outliner:LocalShadows.fmap:sun",
        ),
        Step::Model("choosing Sun cleared the selection", |m, _| {
            expect_selected(m, &[])
        }),
        Step::Page(
            "Details shows the lighting's Sun fields",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "category"
                && !!document.querySelector('[data-fe-id="value:/settings/lighting/sun_lux"]')
                && !document.querySelector('[data-fe-id="value:/settings/lighting/sky_nits"]')"#,
        ),
        Step::Click(
            "click the map in the Outliner",
            "outliner:LocalShadows.fmap:map",
        ),
        Step::Page(
            "Details shows the map's settings again, its lights only counted",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "all"
                && !!document.querySelector('[data-fe-id="value:/settings/clear_color/0"]')
                && (document.querySelector('[data-fe-id="summary:/settings/lighting/lights"]')?.textContent ?? "").includes("3 items")
                && !document.querySelector('[data-fe-id="value:/settings/lighting/lights/0/lumens"]')"#,
        ),
        Step::Disk(
            "another tool rewrites ImportedScene.fmap, open with no unsaved changes",
            |_, content| rewrite_notes(&content.join("Maps/ImportedScene.fmap")),
        ),
        Step::Model("it reloaded by itself, as one undo step", |m, _| {
            let doc = open_doc(m, "Maps/ImportedScene.fmap")?;
            let notes = text_at(m, doc, "/notes");
            let dirty = m.is_dirty(doc).map_err(|e| e.to_string())?;
            if notes.as_deref() == Some(OUTSIDE)
                && !dirty
                && m.undo_label() == Some("Reload ImportedScene.fmap")
            {
                Ok(())
            } else {
                Err(format!(
                    "notes {notes:?} dirty {dirty} undo {:?}",
                    m.undo_label()
                ))
            }
        }),
        Step::Page(
            "the status bar says why",
            r#"(document.querySelector('[data-fe-id="status:notice"]')?.textContent ?? "").includes("Reloaded ImportedScene.fmap")"#,
        ),
        Step::Disk(
            "another tool rewrites LocalShadows.fmap, which has unsaved changes",
            |_, content| rewrite_notes(&content.join("Maps/LocalShadows.fmap")),
        ),
        Step::Page(
            "its panel asks whether to reload or keep the changes",
            r#"!!document.querySelector('[data-fe-id="disk:reload"]') && !!document.querySelector('[data-fe-id="disk:keep"]')"#,
        ),
        Step::Model("nothing was reloaded behind its back", |m, _| {
            let doc = open_doc(m, "Maps/LocalShadows.fmap")?;
            let dirty = m.is_dirty(doc).map_err(|e| e.to_string())?;
            (dirty && text_at(m, doc, "/notes").as_deref() != Some(OUTSIDE))
                .then_some(())
                .ok_or_else(|| format!("dirty {dirty}"))
        }),
        Step::Click("reload it from disk", "disk:reload"),
        Step::Model("it has the file's version, saved", |m, _| {
            let doc = open_doc(m, "Maps/LocalShadows.fmap")?;
            let dirty = m.is_dirty(doc).map_err(|e| e.to_string())?;
            (!dirty && text_at(m, doc, "/notes").as_deref() == Some(OUTSIDE))
                .then_some(())
                .ok_or_else(|| format!("dirty {dirty}"))
        }),
        Step::Page(
            "the question is gone",
            r#"!document.querySelector('[data-fe-id="disk:reload"]')"#,
        ),
        Step::Disk("another tool adds a map", |_, content| {
            std::fs::copy(
                content.join("Maps/Boot.fmap"),
                content.join("Maps/Added.fmap"),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        }),
        Step::Page(
            "the file list shows it",
            r#"!!document.querySelector('[data-fe-id="file:Maps/Added.fmap"]')"#,
        ),
        // The viewport's stats and view modes.
        Step::Click("show the viewport's stats", "viewport:stats"),
        Step::Page(
            "the stats count triangles and instances",
            r#"(() => {
                const t = document.querySelector('[data-fe-id="viewport:stats-text"]')?.textContent ?? "";
                return /\d tris/.test(t) && /\d instances?/.test(t) && /fps|idle/.test(t);
            })()"#,
        ),
        Step::Click("open the view modes", "viewport:mode"),
        Step::Click("show triangles", "viewport:mode:menu:triangles"),
        Step::ViewportDebug("the viewport shows triangles", "triangles"),
        Step::Page(
            "the button names the mode",
            r#"document.querySelector('[data-fe-id="viewport:mode"]')?.textContent === "Triangles""#,
        ),
        Step::Click("open the view modes again", "viewport:mode"),
        Step::Click("back to the lit picture", "viewport:mode:menu:lit"),
        Step::ViewportDebug("the viewport is lit again", "off"),
        // The 3D lines over the picture: the grid and selection bounds at first.
        Step::ViewportLines("the grid and selection bounds show", [true, true, false]),
        Step::Click("open the Show menu", "viewport:show"),
        Step::Click("show lights", "viewport:show:menu:lights"),
        Step::ViewportLines("lights show too", [true, true, true]),
        Step::Click("hide the grid", "viewport:show:menu:grid"),
        Step::ViewportLines("the grid is gone", [false, true, true]),
        Step::Click("show the grid again", "viewport:show:menu:grid"),
        Step::Click("hide lights again", "viewport:show:menu:lights"),
        Step::Click("close the Show menu", "viewport:show"),
        Step::ViewportLines("back to the grid and bounds", [true, true, false]),
        Step::Click("hide the stats", "viewport:stats"),
        Step::Page(
            "the stats are gone",
            r#"!document.querySelector('[data-fe-id="viewport:stats-text"]')"#,
        ),
        // The content browser: folders, new assets, moves, copies, renames, deletes.
        Step::Click("open Content's Add menu", "content:add"),
        Step::Click("add a folder", "content:add:menu:new-folder"),
        Step::Type(
            "name it Caves",
            "content:folder:Maps/New Folder:rename",
            "Caves",
        ),
        Step::Model("Maps/Caves is a folder", |_, content| {
            content
                .join("Maps/Caves")
                .is_dir()
                .then_some(())
                .ok_or_else(|| "no Maps/Caves".to_owned())
        }),
        Step::Click("open Content's Add menu", "content:add"),
        Step::Click("create a material", "content:add:menu:new-material"),
        Step::Type("name it Rock", "file:Maps/New Material.fmat:rename", "Rock"),
        Step::Model(
            "Maps/Rock.fmat is a material named after its file, with a GUID of its own",
            |_, content| {
                let rock = read_json(&content.join("Maps/Rock.fmat"))?;
                if rock["format"] == "fe.material"
                    && rock["name"] == "Rock"
                    && rock["guid"].as_str().is_some_and(|g| g.len() == 36)
                {
                    Ok(())
                } else {
                    Err(format!("{rock}"))
                }
            },
        ),
        Step::Page(
            "Details shows the new material",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "file"
                && !!document.querySelector('[data-fe-id="value:/roughness"]')"#,
        ),
        Step::DragTo(
            "drag Rock.fmat onto the Caves folder in the tree",
            "file:Maps/Rock.fmat",
            "folder:Maps/Caves",
        ),
        Step::Model("it moved into Caves", |_, content| {
            (content.join("Maps/Caves/Rock.fmat").is_file()
                && !content.join("Maps/Rock.fmat").exists())
            .then_some(())
            .ok_or_else(|| "Rock.fmat did not move".to_owned())
        }),
        Step::DoubleClick("enter Caves", "content:folder:Maps/Caves"),
        Step::RightClick("right-click Rock.fmat", "file:Maps/Caves/Rock.fmat"),
        Step::Page(
            "its menu offers rename, duplicate and delete",
            r#"!!document.querySelector('[data-fe-id="content:menu:rename"]')
                && !!document.querySelector('[data-fe-id="content:menu:duplicate"]')
                && !document.querySelector('[data-fe-id="content:menu:delete"]')?.disabled"#,
        ),
        Step::Click("duplicate it", "content:menu:duplicate"),
        Step::Model("the copy has its own GUID and name", |_, content| {
            let rock = read_json(&content.join("Maps/Caves/Rock.fmat"))?;
            let copy = read_json(&content.join("Maps/Caves/Rock 2.fmat"))?;
            if copy["name"] == "Rock 2" && copy["guid"] != rock["guid"] {
                Ok(())
            } else {
                Err(format!("{copy}"))
            }
        }),
        Step::Click("pick the copy", "file:Maps/Caves/Rock 2.fmat"),
        Step::Key("press F2", "F2", 113),
        Step::Type(
            "rename it Pebble",
            "file:Maps/Caves/Rock 2.fmat:rename",
            "Pebble",
        ),
        Step::Model("it is Pebble.fmat, named Pebble", |_, content| {
            let pebble = read_json(&content.join("Maps/Caves/Pebble.fmat"))?;
            (pebble["name"] == "Pebble" && !content.join("Maps/Caves/Rock 2.fmat").exists())
                .then_some(())
                .ok_or_else(|| format!("{pebble}"))
        }),
        Step::Key("press Delete", "Delete", 46),
        Step::Page(
            "a dialog asks, naming the recycle bin",
            r#"(document.querySelector('[data-fe-id="dialog"]')?.textContent ?? "").includes("recycle bin")"#,
        ),
        Step::Click("delete it", "dialog:confirm"),
        Step::Model("Pebble.fmat is gone", |_, content| {
            (!content.join("Maps/Caves/Pebble.fmat").exists())
                .then_some(())
                .ok_or_else(|| "Pebble.fmat is still there".to_owned())
        }),
        Step::Disk("another file starts using Rock.fmat", |_, content| {
            let rock = read_json(&content.join("Maps/Caves/Rock.fmat"))?;
            let mut user = rock.clone();
            user["guid"] = json!("5b7e2a10-3c4d-4e5f-8a9b-0c1d2e3f4a5b");
            user["name"] = json!("Uses");
            user["notes"] = rock["guid"].clone();
            std::fs::write(
                content.join("Maps/Caves/Uses.fmat"),
                serde_json::to_string_pretty(&user).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())
        }),
        Step::Page(
            "Content lists it",
            r#"!!document.querySelector('[data-fe-id="file:Maps/Caves/Uses.fmat"]')"#,
        ),
        Step::RightClick("right-click Rock.fmat", "file:Maps/Caves/Rock.fmat"),
        Step::Click("delete it", "content:menu:delete"),
        Step::Page(
            "the dialog names the file that uses it",
            r#"(document.querySelector('[data-fe-id="dialog:users"]')?.textContent ?? "").includes("Maps/Caves/Uses.fmat")"#,
        ),
        Step::Click("cancel", "dialog:cancel"),
        Step::Model("Rock.fmat stays", |_, content| {
            content
                .join("Maps/Caves/Rock.fmat")
                .is_file()
                .then_some(())
                .ok_or_else(|| "Rock.fmat was deleted".to_owned())
        }),
        // Material instances (D-031): made from a material's menu, pointing at it.
        Step::RightClick("right-click Rock.fmat again", "file:Maps/Caves/Rock.fmat"),
        Step::Click("make an instance of it", "content:menu:new-instance"),
        Step::Type(
            "name it Mossy Rock",
            "file:Maps/Caves/Rock Instance.fmi:rename",
            "Mossy Rock",
        ),
        Step::Model(
            "Mossy Rock.fmi is an instance of Rock that overrides nothing yet",
            |_, content| {
                let rock = read_json(&content.join("Maps/Caves/Rock.fmat"))?;
                let mossy = read_json(&content.join("Maps/Caves/Mossy Rock.fmi"))?;
                if mossy["format"] == "fe.material_instance"
                    && mossy["name"] == "Mossy Rock"
                    && mossy["parent"] == rock["guid"]
                    && mossy.get("roughness").is_none()
                {
                    Ok(())
                } else {
                    Err(format!("{mossy}"))
                }
            },
        ),
        Step::Page(
            "Details shows the instance and its parent",
            r#"document.querySelector('[data-fe-id="details"]')?.dataset.feScope === "file"
                && !!document.querySelector('[data-fe-id="value:/parent"]')"#,
        ),
        Step::Click("show Content as tiles", "content:view-grid"),
        Step::Page(
            "the items are tiles, sized by the slider",
            r#"!!document.querySelector('.content-items.grid [data-fe-id="file:Maps/Caves/Rock.fmat"]')
                && !!document.querySelector('[data-fe-id="content:size"]')"#,
        ),
        Step::Click("back to the list", "content:view-list"),
        Step::Type("search Content for Base", "content:search", "Base"),
        Step::RightClick(
            "right-click a material the helmet's import made",
            "file:Imported/Helmet/Materials/Base.fmat",
        ),
        Step::Page(
            "rename and delete are off: the import owns it",
            r#"(() => {
                const del = document.querySelector('[data-fe-id="content:menu:delete"]');
                return !!del && del.disabled && del.textContent.includes("Imported/Helmet.fimport")
                    && document.querySelector('[data-fe-id="content:menu:rename"]')?.disabled === true;
            })()"#,
        ),
        Step::Key("close the menu", "Escape", 27),
        // The Stack panel (D-031 slice 3e): a stack material's layers as baked thumbnails.
        Step::Type(
            "search Content for RustedIron",
            "content:search",
            "RustedIron",
        ),
        Step::DoubleClick(
            "open RustedIron.fmat, a material with two layers",
            "file:Materials/Stacks/RustedIron.fmat",
        ),
        Step::Page(
            "its Stack panel shows Pits over Rust over the base, every thumbnail baked",
            // The tab's panel (Details shows the chosen file with one too).
            r#"(() => {
                const panel = [...document.querySelectorAll('[data-fe-id="stack:panel"]')]
                    .find((p) => !p.closest('[data-fe-id="details"]'));
                if (!panel) return false;
                const rows = [...panel.querySelectorAll('[data-fe-id^="stack:row:"]')].map((r) => r.dataset.feId);
                const thumbs = [...panel.querySelectorAll('img')];
                return rows.join() === "stack:row:1,stack:row:0,stack:row:base"
                    && panel.querySelector('[data-fe-id="stack:show:1"]')?.textContent === "Pits"
                    && thumbs.length === 8 && thumbs.every((t) => t.src.startsWith("data:image/png;base64,"))
                    && !document.querySelector('[data-fe-id="stack:error"]');
            })()"#,
        ),
        Step::Click("move Rust up", "stack:up:0"),
        Step::Model("Rust is the top layer now", |m, _| {
            expect_json(
                m,
                "Materials/Stacks/RustedIron.fmat",
                "/layers/1/name",
                Some(r#""Rust""#),
            )
        }),
        Step::Page(
            "the panel follows, rebaked",
            r#"[...document.querySelectorAll('[data-fe-id="stack:panel"]')].every((p) =>
                p.querySelector('[data-fe-id="stack:show:1"]')?.textContent === "Rust"
                && p.getAttribute("aria-busy") === "false")"#,
        ),
        Step::Click("undo the move", "toolbar:undo"),
        Step::Model("Pits is on top again", |m, _| {
            expect_json(
                m,
                "Materials/Stacks/RustedIron.fmat",
                "/layers/1/name",
                Some(r#""Pits""#),
            )
        }),
        Step::Click("show Pits", "stack:show:1"),
        Step::Page(
            "Pits is selected in the properties",
            r#"!!document.querySelector('[data-fe-id="select:/layers/1"]')?.closest(".fe-section-head.selected")"#,
        ),
    ]
}

/// A file's JSON.
fn read_json(file: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))
}

/// The notes the crashed session left in Meshes.fmap, and those another tool writes.
const RECOVERED: &str = "Unsaved notes from a session that crashed";
const OUTSIDE: &str = "Changed outside the editor";

/// Before the editor starts: edits Meshes.fmap and autosaves into `saved`, as a session
/// that then crashed.
pub(crate) fn seed_crash(content: &Path, saved: &Path) -> Result<(), BoxError> {
    let mut model = crate::kinds::editor_model();
    let doc = model.open(content.join("Maps/Meshes.fmap"))?;
    model.execute(
        "doc.set",
        &fe_editor_model::Node::from_serialize(
            &json!({"doc": doc, "path": "/notes", "value": RECOVERED}),
        )?,
    )?;
    model.autosave(saved.join("Autosave"))?;
    Ok(())
}

/// Sets a map's notes on disk, keeping the rest.
fn rewrite_notes(file: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let mut value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    value["notes"] = json!(OUTSIDE);
    let text = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    std::fs::write(file, text + "\n").map_err(|e| e.to_string())
}

/// The open document whose file ends with `name`.
/// Two cameras in the same place looking at the same point.
fn same_camera(a: &Camera, b: &Camera) -> Result<(), String> {
    if a.position.distance(b.position) < 1e-3 && a.target.distance(b.target) < 1e-3 {
        Ok(())
    } else {
        Err(format!(
            "camera at {} looking at {}, expected {} and {}",
            a.position, a.target, b.position, b.target
        ))
    }
}

fn open_doc(m: &EditorModel, name: &str) -> Result<DocId, String> {
    m.documents()
        .into_iter()
        .find(|&d| m.file(d).is_ok_and(|f| f.ends_with(name)))
        .ok_or_else(|| format!("{name} is not open"))
}

/// The value at `path` of the open file ending with `name`, as compact JSON, is `want`
/// (`None`: there is nothing there).
fn expect_json(m: &EditorModel, name: &str, path: &str, want: Option<&str>) -> Result<(), String> {
    let doc = open_doc(m, name)?;
    let got = m
        .get(doc, path)
        .map_err(|e| e.to_string())?
        .map(|n| n.to_compact_text());
    if got.as_deref() == want {
        Ok(())
    } else {
        Err(format!("{path} is {got:?}, expected {want:?}"))
    }
}

/// ImportedScene.fmap is back as it was opened: no unsaved changes, no editor sections.
fn expect_imported_clean(m: &EditorModel) -> Result<(), String> {
    let doc = open_doc(m, "Maps/ImportedScene.fmap")?;
    if m.is_dirty(doc).map_err(|e| e.to_string())? {
        return Err("ImportedScene.fmap has unsaved changes".to_owned());
    }
    expect_json(m, "Maps/ImportedScene.fmap", "/editor", None)?;
    for scene in SCENE {
        expect_json(
            m,
            "Maps/ImportedScene.fmap",
            &format!("{scene}/editor"),
            None,
        )?;
    }
    expect_json(m, "Maps/ImportedScene.fmap", "/settings/scenes/3", None)
}

fn text_at(m: &EditorModel, doc: DocId, path: &str) -> Option<String> {
    m.get(doc, path)
        .ok()
        .flatten()
        .and_then(|n| n.as_str().map(str::to_owned))
}

/// A placement's translation in ImportedScene.fmap.
fn placement_translation(m: &EditorModel, placement: &str) -> Result<[f64; 3], String> {
    let doc = open_doc(m, "Maps/ImportedScene.fmap")?;
    let node = m
        .get(doc, &format!("{placement}/translation"))
        .map_err(|e| e.to_string())?
        .ok_or("no translation")?;
    let v: Vec<f64> = node.to_typed().map_err(|e| e.to_string())?;
    v.try_into().map_err(|v| format!("{v:?}"))
}

/// The selection is exactly these paths, in order.
fn expect_selected(m: &EditorModel, want: &[&str]) -> Result<(), String> {
    let got: Vec<String> = m.selection().iter().map(|i| i.path.to_string()).collect();
    if got == want {
        Ok(())
    } else {
        Err(format!("selection {got:?}, expected {want:?}"))
    }
}

/// `field` (a path under each light) of LocalShadows.fmap's three lights.
fn expect_lights(m: &EditorModel, field: &str, want: &[Option<f64>; 3]) -> Result<(), String> {
    let doc = m
        .documents()
        .into_iter()
        .find(|&d| {
            m.file(d)
                .is_ok_and(|f| f.ends_with("Maps/LocalShadows.fmap"))
        })
        .ok_or("LocalShadows.fmap is not open")?;
    let got: Vec<Option<f64>> = LIGHT
        .iter()
        .map(|l| {
            m.get(doc, &format!("{l}/{field}"))
                .ok()
                .flatten()
                .and_then(|n| n.as_f64())
        })
        .collect();
    let near = got.iter().zip(want).all(|(g, w)| match (g, w) {
        (Some(g), Some(w)) => (g - w).abs() < 1e-4,
        (None, None) => true,
        _ => false,
    });
    if near {
        Ok(())
    } else {
        Err(format!("{field} {got:?}, expected {want:?}"))
    }
}

/// LocalShadows.fmap's first spot points along `want` (within the drag's pixel rounding),
/// and the map is (or is not) dirty.
fn expect_spot(m: &EditorModel, want: [f64; 3], dirty: bool) -> Result<(), String> {
    let doc = m
        .documents()
        .into_iter()
        .find(|&d| {
            m.file(d)
                .is_ok_and(|f| f.ends_with("Maps/LocalShadows.fmap"))
        })
        .ok_or("LocalShadows.fmap is not open")?;
    let got: Vec<f64> = (0..3)
        .filter_map(|i| {
            m.get(
                doc,
                &format!("/settings/lighting/lights/0/spot/direction/{i}"),
            )
            .ok()
            .flatten()
            .and_then(|n| n.as_f64())
        })
        .collect();
    let is_dirty = m.is_dirty(doc).map_err(|e| e.to_string())?;
    let near = got.len() == 3 && got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.05);
    if near && is_dirty == dirty {
        Ok(())
    } else {
        Err(format!(
            "direction {got:?} dirty {is_dirty}, expected about {want:?} dirty {dirty}"
        ))
    }
}

/// The placement the picker steps edit, and the scenes they choose between.
const PLACED: &str = "value:/settings/scenes/1/scene";

/// WM_MOUSELEAVE, which the windows crate files under another feature.
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Mouse message key flags (`MK_*`), as `WM_AUTO_MOUSE` forwards them.
const MK_LBUTTON: usize = 0x0001;
const MK_RBUTTON: usize = 0x0002;
const MK_MBUTTON: usize = 0x0010;
const MK_SHIFT: usize = 0x0004;
const MK_CONTROL: usize = 0x0008;

/// LocalShadows.fmap's lights: two spots (warm and cool) and a point light.
const LIGHT: [&str; 3] = [
    "/settings/lighting/lights/0",
    "/settings/lighting/lights/1",
    "/settings/lighting/lights/2",
];
const HELMET: &str = "084da671-a653-4c51-83c4-0bc9ee3befb7";
/// ImportedScene.fmap's placements: the stage, the helmet and the suit; where the helmet and
/// the suit stand (their placements' translations, on the pedestals).
const SCENE: [&str; 3] = [
    "/settings/scenes/0",
    "/settings/scenes/1",
    "/settings/scenes/2",
];
const HELMET_AT: [f32; 3] = [-1.6, 1.51, 0.0];
const SUIT_AT: [f32; 3] = [1.6, 1.5, 0.0];
const SUIT: &str = "dcc53c6e-743c-4a2b-87ec-c55fb46ee6f2";
/// The stage's imported stone material, and the SampleGame material instance RedGlossy.fmi.
const STAGE_STONE: &str = "2201446d-fe0f-4b45-800b-cfa59019c714";
const RED_GLOSSY: &str = "cc317be9-11ed-445d-84a5-19d39b20a0ef";

/// ImportedScene.fmap's second placement holds `scene`, and the map is (or is not) dirty.
fn expect_placed(m: &EditorModel, scene: &str, dirty: bool) -> Result<(), String> {
    let doc = m
        .documents()
        .into_iter()
        .find(|&d| {
            m.file(d)
                .is_ok_and(|f| f.ends_with("Maps/ImportedScene.fmap"))
        })
        .ok_or("ImportedScene.fmap is not open")?;
    let placed = m
        .get(doc, "/settings/scenes/1/scene")
        .map_err(|e| e.to_string())?
        .and_then(|n| n.as_str().map(str::to_owned));
    let is_dirty = m.is_dirty(doc).map_err(|e| e.to_string())?;
    if placed.as_deref() == Some(scene) && is_dirty == dirty {
        Ok(())
    } else {
        Err(format!(
            "scene {placed:?} dirty {is_dirty}, expected {scene} dirty {dirty}"
        ))
    }
}

fn boot(m: &EditorModel) -> Result<DocId, String> {
    m.documents()
        .into_iter()
        .find(|&d| m.file(d).is_ok_and(|f| f.ends_with(BOOT)))
        .ok_or_else(|| "Boot.fmap is not open".to_owned())
}

/// Whether a document of the file whose path ends with `suffix` is open.
fn is_open(m: &EditorModel, suffix: &str) -> bool {
    m.documents()
        .into_iter()
        .any(|d| m.file(d).is_ok_and(|f| f.ends_with(suffix)))
}

/// The tint (an `f32` in the cooker, so compared as one) and whether the map is dirty.
fn expect_tint(m: &EditorModel, value: f32, dirty: bool) -> Result<(), String> {
    let doc = boot(m)?;
    let tint = m
        .get(doc, TINT)
        .map_err(|e| e.to_string())?
        .and_then(|n| n.as_f64())
        .map(|v| v as f32);
    let is_dirty = m.is_dirty(doc).map_err(|e| e.to_string())?;
    if tint == Some(value) && is_dirty == dirty {
        Ok(())
    } else {
        Err(format!(
            "tint {tint:?} dirty {is_dirty}, expected {value} dirty {dirty}"
        ))
    }
}

/// Posts a mouse message for the window procedure to forward (see `WM_AUTO_MOUSE`).
/// Where the main viewport shows world point `point`, in client pixels (`Err(Tick::Done)`
/// when the viewports are turned off).
fn projected(host: &Host, point: [f32; 3]) -> Result<(i32, i32), Tick> {
    if !host.viewports.enabled() {
        return Err(Tick::Done);
    }
    let (Some(camera), Some((x, y, w, h))) = (
        host.viewports.camera(VIEWPORT),
        host.viewports.rect(VIEWPORT),
    ) else {
        return Err(Tick::Retry("the viewport has no camera yet".into()));
    };
    let ndc = camera
        .view_projection(w as f32 / h.max(1) as f32)
        .project_point3(Vec3::from(point));
    if ndc.x.abs() > 0.95 || ndc.y.abs() > 0.95 {
        return Err(Tick::Fail(format!("{point:?} is outside the view ({ndc})")));
    }
    Ok((
        x + ((ndc.x * 0.5 + 0.5) * w as f32) as i32,
        y + ((0.5 - ndc.y * 0.5) * h as f32) as i32,
    ))
}

fn post_mouse(host: &Host, msg: u32, keys: usize, at: (i32, i32)) {
    let lparam = LPARAM((((at.1 & 0xFFFF) << 16) | (at.0 & 0xFFFF)) as isize);
    let wparam = WPARAM(((msg as usize) << 16) | keys);
    // SAFETY: our own window.
    let _ = unsafe { PostMessageW(Some(host.hwnd), WM_AUTO_MOUSE, wparam, lparam) };
}

/// A script that finds an element by `data-fe-id` (scrolled into view first, with `scroll`):
/// its centre in CSS pixels, the device pixel ratio and the releases the page has seen (null
/// before the recorder runs), or null.
fn locate(target: &str, scroll: bool) -> String {
    let selector = serde_json::to_string(&format!("[data-fe-id={}]", json!(target)))
        .expect("a string serializes");
    let scroll = if scroll {
        "e.scrollIntoView({block: 'nearest'});"
    } else {
        ""
    };
    format!(
        "(() => {{ const e = document.querySelector({selector}); if (!e) return null; \
         {scroll} const r = e.getBoundingClientRect(); \
         if (r.width === 0 || r.height === 0) return null; \
         return {{x: r.x + r.width / 2, y: r.y + r.height / 2, dpr: devicePixelRatio, \
         ups: window.feUps ?? null}}; }})()"
    )
}

pub(crate) struct Auto {
    report: PathBuf,
    content: PathBuf,
    steps: Vec<Step>,
    index: usize,
    /// Progress within a step that takes several calls.
    phase: u32,
    /// Where the click in progress is, in window pixels.
    at: (i32, i32),
    /// A `DragTo`'s start and end, in window pixels.
    start: (i32, i32),
    goal: (i32, i32),
    /// Window pixels per CSS pixel, from the last element located.
    dpr: f64,
    /// Releases the page had seen before the click in progress released.
    ups: Value,
    pending: Option<Pending>,
    step_started: Instant,
    next_try: Instant,
    /// Why the current step is not done yet.
    waiting_on: Option<String>,
    results: Vec<Value>,
    failed: bool,
    screenshot: Option<PathBuf>,
    /// The main viewport's camera as the last camera step left it.
    camera: Option<Camera>,
    /// After a failure: what the page showed (its status bar, the mouse events it got).
    diagnosis: Option<Value>,
}

/// What one tick of a step came to.
enum Tick {
    Done,
    /// Try again after the poll interval (why not yet).
    Retry(String),
    /// Waiting on a call that has not completed.
    Busy,
    Fail(String),
}

impl Auto {
    pub(crate) fn new(report: PathBuf, content: PathBuf) -> Auto {
        Auto {
            report,
            content,
            steps: scenario(),
            index: 0,
            phase: 0,
            at: (0, 0),
            start: (0, 0),
            goal: (0, 0),
            dpr: 1.0,
            ups: Value::Null,
            pending: None,
            step_started: Instant::now(),
            next_try: Instant::now(),
            waiting_on: None,
            results: Vec::new(),
            failed: false,
            screenshot: None,
            camera: None,
            diagnosis: None,
        }
    }

    /// Advances the scenario; false when it has ended (passed or failed).
    pub(crate) fn step(&mut self, host: &mut Host) -> bool {
        if self.failed {
            return self.diagnose(host);
        }
        if self.index >= self.steps.len() {
            return false;
        }
        if Instant::now() < self.next_try {
            return true;
        }
        let tick = self.tick(host);
        let what = self.steps[self.index].what();
        let ms = self.step_started.elapsed().as_secs_f64() * 1000.0;
        match tick {
            Tick::Busy => {}
            Tick::Retry(why) => {
                let timeout = match self.steps[self.index] {
                    Step::Viewport(..) => VIEWPORT_TIMEOUT,
                    _ => STEP_TIMEOUT,
                };
                if self.step_started.elapsed() > timeout {
                    self.fail(what, ms, format!("timed out: {why}"));
                } else {
                    self.waiting_on = Some(why);
                    self.next_try = Instant::now() + POLL;
                }
            }
            Tick::Fail(why) => self.fail(what, ms, why),
            Tick::Done => {
                println!("fe-editor --auto: [PASS] {what} ({ms:.0} ms)");
                self.results
                    .push(json!({"step": what, "ok": true, "ms": ms.round()}));
                self.index += 1;
                self.phase = 0;
                self.waiting_on = None;
                self.step_started = Instant::now();
            }
        }
        self.failed || self.index < self.steps.len()
    }

    /// After a failure: reads the page's state and takes a screenshot (bounded by the step
    /// timeout); false when done.
    fn diagnose(&mut self, host: &Host) -> bool {
        if self.step_started.elapsed() > STEP_TIMEOUT {
            return false;
        }
        if self.diagnosis.is_none() {
            let js = r#"({
                status: document.querySelector('[data-fe-id="status:notice"]')?.textContent ?? null,
                mouse: window.feMouse ?? null,
                errors: window.feErrors ?? null,
                url: location.href,
                body: document.body?.innerHTML.slice(0, 400) ?? null,
                focus: document.hasFocus(),
            })"#;
            match self.call(|| host.script(js)) {
                None => {}
                Some(result) => {
                    self.diagnosis = Some(result.unwrap_or_else(Value::String));
                }
            }
            return true;
        }
        match self.call(|| host.devtools("Page.captureScreenshot", &json!({"format": "png"}))) {
            None => true,
            Some(Ok(v)) => {
                let _ = self.save_screenshot(&v);
                false
            }
            Some(Err(_)) => false,
        }
    }

    fn fail(&mut self, what: &str, ms: f64, why: String) {
        println!("fe-editor --auto: [FAIL] {what}: {why}");
        self.results
            .push(json!({"step": what, "ok": false, "ms": ms.round(), "error": why}));
        self.failed = true;
        self.pending = None;
        self.step_started = Instant::now();
    }

    /// The result of the pending call, once it has completed (and clears it).
    fn take(&mut self) -> Option<Result<Value, String>> {
        let done = self.pending.as_ref()?.borrow_mut().take()?;
        self.pending = None;
        Some(done.and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string())))
    }

    /// Runs `call` once, then reports its result when it completes.
    fn call(&mut self, call: impl FnOnce() -> Pending) -> Option<Result<Value, String>> {
        if self.pending.is_none() {
            self.pending = Some(call());
        }
        self.take()
    }

    fn tick(&mut self, host: &mut Host) -> Tick {
        let step = &self.steps[self.index];
        match *step {
            Step::Page(_, expr) => match self.call(|| host.script(expr)) {
                None => Tick::Busy,
                Some(Ok(Value::Bool(true))) => Tick::Done,
                Some(Ok(v)) => Tick::Retry(format!("the page says {v}")),
                Some(Err(e)) => Tick::Fail(e),
            },
            Step::Click(_, target) => self.click(host, target, 0, 0),
            Step::ClickWith(_, target, keys) => self.click(host, target, 0, keys),
            Step::DoubleClick(_, target) => self.double_click(host, target),
            Step::Type(_, target, text) => self.type_text(host, target, text),
            Step::Model(_, check) => match check(&host.model, &self.content) {
                Ok(()) => Tick::Done,
                Err(why) => Tick::Retry(why),
            },
            Step::ViewportModel(_, check) => {
                if !host.viewports.enabled() {
                    return Tick::Done;
                }
                match check(&host.model, &self.content) {
                    Ok(()) => Tick::Done,
                    Err(why) => Tick::Retry(why),
                }
            }
            Step::DragTo(_, from, to) => self.drag_to(host, from, to),
            Step::RightClick(_, target) => self.right_click(host, target),
            Step::ViewportClick(_, target) => {
                if host.viewports.enabled() {
                    self.click(host, target, 0, 0)
                } else {
                    Tick::Done
                }
            }
            Step::Reload(_) => match self.phase {
                // Mark the page, reload, and wait for a page without the mark.
                0 => match self.call(|| host.script("window.feAutoMark = 1; true")) {
                    None => Tick::Busy,
                    Some(Err(e)) => Tick::Fail(e),
                    Some(Ok(_)) => {
                        // SAFETY: valid webview on its UI thread.
                        if let Err(e) = unsafe { host.webview.Reload() } {
                            return Tick::Fail(e.to_string());
                        }
                        self.phase = 1;
                        Tick::Retry("reloading".into())
                    }
                },
                // The new page gets the recorder once it has loaded.
                _ => match self.call(|| {
                    host.script(&format!(
                        "(typeof window.feAutoMark === 'undefined' && document.readyState === 'complete')                          ? ({RECORDER}, true) : false"
                    ))
                }) {
                    None => Tick::Busy,
                    Some(Ok(Value::Bool(true))) => Tick::Done,
                    Some(Ok(_)) => Tick::Retry("the old page is still there".into()),
                    Some(Err(e)) => Tick::Fail(e),
                },
            },
            // Register it for pages to come, then run it on this one.
            Step::OnEveryPage(_, source) => {
                let result = if self.phase == 0 {
                    self.call(|| {
                        host.devtools(
                            "Page.addScriptToEvaluateOnNewDocument",
                            &json!({ "source": source }),
                        )
                    })
                } else {
                    self.call(|| host.script(source))
                };
                match result {
                    None => Tick::Busy,
                    Some(Err(e)) => Tick::Fail(e),
                    Some(Ok(_)) if self.phase == 0 => {
                        self.phase = 1;
                        Tick::Busy
                    }
                    Some(Ok(_)) => Tick::Done,
                }
            }
            Step::Drag(_, target, dx) => self.drag(host, target, dx),
            Step::Disk(_, change) => match change(&host.model, &self.content) {
                Ok(()) => Tick::Done,
                Err(why) => Tick::Fail(why),
            },
            Step::Key(_, key, code) => {
                let event = |kind: &str| {
                    json!({
                        "type": kind, "key": key, "code": key,
                        "windowsVirtualKeyCode": code, "nativeVirtualKeyCode": code,
                    })
                };
                let kind = if self.phase == 0 { "rawKeyDown" } else { "keyUp" };
                match self.call(|| host.devtools("Input.dispatchKeyEvent", &event(kind))) {
                    None => Tick::Busy,
                    Some(Err(e)) => Tick::Fail(e),
                    Some(Ok(_)) if self.phase == 0 => {
                        self.phase = 1;
                        Tick::Busy
                    }
                    Some(Ok(_)) => Tick::Done,
                }
            }
            Step::Release(_) => {
                post_mouse(host, WM_LBUTTONUP, 0, self.at);
                Tick::Done
            }
            Step::Viewport(_, map) => self.viewport(host, map),
            Step::ViewportMouse(_, msg, keys, dx, dy) => match self.viewport_point(host, dx, dy) {
                Err(tick) => tick,
                Ok(at) => {
                    post_mouse(host, msg, keys, at);
                    Tick::Done
                }
            },
            Step::ViewportWheel(_, notches) => match self.viewport_point(host, 0, 0) {
                Err(tick) => tick,
                Ok(at) => {
                    let mut p = POINT { x: at.0, y: at.1 };
                    // SAFETY: our own window and a point.
                    let _ = unsafe { ClientToScreen(host.hwnd, &mut p) };
                    let wparam = WPARAM(((notches * 120) as u16 as usize) << 16);
                    let lparam = LPARAM((((p.y & 0xFFFF) << 16) | (p.x & 0xFFFF)) as isize);
                    // Wheels carry their delta where posted mouse messages carry the message:
                    // routed directly (on this thread, as the window procedure would).
                    crate::viewport_input::route_mouse(host.hwnd, WM_MOUSEWHEEL, wparam, lparam, true);
                    Tick::Done
                }
            },
            Step::WindowKey(_, msg, vk) => {
                // SAFETY: our own window.
                let _ = unsafe { PostMessageW(Some(host.hwnd), msg, WPARAM(usize::from(vk)), LPARAM(0)) };
                Tick::Done
            }
            Step::Wait(_, ms) => {
                if self.step_started.elapsed() >= Duration::from_millis(ms) {
                    Tick::Done
                } else {
                    Tick::Retry("waiting".into())
                }
            }
            Step::ViewportClickAt(_, point, keys) => match projected(host, point) {
                Err(tick) => tick,
                Ok(at) => {
                    post_mouse(host, WM_LBUTTONDOWN, MK_LBUTTON | keys, at);
                    post_mouse(host, WM_LBUTTONUP, keys, at);
                    Tick::Done
                }
            },
            Step::ViewportGizmoDrag(_, axis, pixels) => {
                if !host.viewports.enabled() {
                    return Tick::Done;
                }
                match host.viewports.gizmo_axis(VIEWPORT, &host.model, axis) {
                    None => Tick::Retry("the viewport shows no gizmo yet".into()),
                    Some((at, dir)) => {
                        post_mouse(host, WM_LBUTTONDOWN, MK_LBUTTON, at);
                        let point = |k: f32| {
                            (
                                at.0 + (dir.0 * pixels * k).round() as i32,
                                at.1 + (dir.1 * pixels * k).round() as i32,
                            )
                        };
                        for k in 1..=4 {
                            post_mouse(host, WM_MOUSEMOVE, MK_LBUTTON, point(k as f32 / 4.0));
                        }
                        post_mouse(host, WM_LBUTTONUP, 0, point(1.0));
                        Tick::Done
                    }
                }
            }
            Step::ViewportHoverAt(_, point) => match projected(host, point) {
                Err(tick) => tick,
                Ok(at) => {
                    post_mouse(host, WM_MOUSEMOVE, 0, at);
                    Tick::Done
                }
            },
            Step::ViewportDebug(_, want) => {
                if !host.viewports.enabled() {
                    return Tick::Done;
                }
                let want = want.parse::<fe_game::view::DebugView>().ok();
                match host.viewports.debug_view(VIEWPORT) {
                    got if got == want => Tick::Done,
                    got => Tick::Retry(format!("showing {got:?}")),
                }
            }
            Step::ViewportGame(_, want) => {
                if !host.viewports.enabled() {
                    return Tick::Done;
                }
                match host.viewports.game_view(VIEWPORT) {
                    Some(got) if got == want => Tick::Done,
                    got => Tick::Retry(format!("game view {got:?}")),
                }
            }
            Step::Fullscreen(_, want) => {
                if !host.viewports.enabled() || crate::host::fullscreen() == want {
                    Tick::Done
                } else {
                    Tick::Retry(format!("fullscreen {}", !want))
                }
            }
            Step::ViewportLines(_, [grid, selection, lights]) => {
                if !host.viewports.enabled() {
                    return Tick::Done;
                }
                let want = fe_game::view::ViewLines {
                    grid,
                    selection,
                    lights,
                };
                match host.viewports.lines(VIEWPORT) {
                    Some(got) if got == want => Tick::Done,
                    got => Tick::Retry(format!("drawing {got:?}")),
                }
            }
            Step::ViewportHovered(_, want) => {
                if !host.viewports.enabled() {
                    return Tick::Done;
                }
                match host.viewports.hovered(VIEWPORT) {
                    got if got == want => Tick::Done,
                    got => Tick::Retry(format!("hovering {got:?}")),
                }
            }
            Step::ViewportSelected(_, want) => {
                if !host.viewports.enabled() {
                    return Tick::Done;
                }
                // The selection may already be the one wanted: the click's answer comes first
                // (else it lands later and moves Details back to the level).
                if host.viewports.clicking(VIEWPORT) {
                    return Tick::Retry("the click waits for its pick".to_owned());
                }
                match expect_selected(&host.model, want) {
                    Ok(()) => Tick::Done,
                    Err(why) => Tick::Retry(why),
                }
            }
            Step::Camera(_, check) => {
                if !host.viewports.enabled() {
                    return Tick::Done;
                }
                let (Some(now), Some(framing)) = (host.viewports.camera(VIEWPORT), host.viewports.framing_camera(VIEWPORT)) else {
                    return Tick::Retry("the viewport has no camera yet".into());
                };
                let before = self.camera.unwrap_or(now);
                match check(&now, &before, &framing) {
                    Ok(()) => {
                        self.camera = Some(now);
                        Tick::Done
                    }
                    Err(why) => Tick::Retry(why),
                }
            }
            Step::Screenshot(_) => {
                match self.call(|| host.devtools("Page.captureScreenshot", &json!({"format": "png"})))
                {
                    None => Tick::Busy,
                    Some(Err(e)) => Tick::Fail(e),
                    Some(Ok(v)) => match self.save_screenshot(&v) {
                        Ok(()) => Tick::Done,
                        Err(e) => Tick::Fail(e.to_string()),
                    },
                }
            }
        }
    }

    /// Finds the element and clicks its centre: a move, a press and a release, a poll apart,
    /// through the window procedure. Uses phases 0 to 3 (`self.phase` relative to `base`).
    /// Moves to the element, presses once its position has held for a poll (a late render
    /// can still move it), and releases, failing if the press moved it. It is done once the
    /// page has seen the release: the next step's first look scrolls, and scripts and input
    /// reach the page by separate paths, so that scroll could otherwise move the element out
    /// from under the release.
    fn click(&mut self, host: &Host, target: &str, base: u32, keys: usize) -> Tick {
        let post = |msg: u32, keys: usize, at: (i32, i32)| post_mouse(host, msg, keys, at);
        let phase = self.phase - base;
        if phase >= 3 {
            // The element may be gone (the click removed it): only the count matters.
            return match self.call(|| host.script("window.feUps ?? null")) {
                None => Tick::Busy,
                Some(Err(e)) => Tick::Fail(e),
                // A page without the recorder is a new one: the release reached the old.
                Some(Ok(ups)) if ups.is_null() || ups != self.ups => Tick::Done,
                Some(Ok(_)) => {
                    Tick::Retry(format!("the release on {target} has not reached the page"))
                }
            };
        }
        // Only the first look scrolls: later ones must see the element move, not move it.
        let found = match self.call(|| host.script(&locate(target, phase == 0))) {
            None => return Tick::Busy,
            Some(Err(e)) => return Tick::Fail(e),
            Some(Ok(Value::Null)) => return Tick::Retry(format!("no element {target}")),
            Some(Ok(at)) => at,
        };
        let dpr = found["dpr"].as_f64().unwrap_or(1.0);
        let at = (
            (found["x"].as_f64().unwrap_or(0.0) * dpr).round() as i32,
            (found["y"].as_f64().unwrap_or(0.0) * dpr).round() as i32,
        );
        match phase {
            0 => {
                self.dpr = dpr;
                self.at = at;
                post(WM_MOUSEMOVE, keys, self.at);
                self.phase += 1;
                Tick::Retry("moved".into())
            }
            1 if at != self.at => {
                self.at = at;
                post(WM_MOUSEMOVE, keys, self.at);
                Tick::Retry(format!("{target} is still moving"))
            }
            1 => {
                post(WM_LBUTTONDOWN, MK_LBUTTON | keys, self.at);
                self.phase += 1;
                Tick::Retry("pressed".into())
            }
            _ => {
                post(WM_LBUTTONUP, keys, self.at);
                if at == self.at {
                    self.ups = found["ups"].clone();
                    self.phase += 1;
                    Tick::Retry("released".into())
                } else {
                    Tick::Fail(format!(
                        "{target} moved under the press, from {:?} to {at:?} (device pixels)",
                        self.at
                    ))
                }
            }
        }
    }

    /// Clicks the element, then presses again (`WM_LBUTTONDBLCLK`, which WebView2 counts as a
    /// double-click) and releases.
    fn double_click(&mut self, host: &Host, target: &str) -> Tick {
        match self.phase {
            0..4 => match self.click(host, target, 0, 0) {
                Tick::Done => {
                    self.phase = 4;
                    Tick::Retry("clicked once".into())
                }
                t => t,
            },
            4 => {
                post_mouse(host, WM_LBUTTONDBLCLK, MK_LBUTTON, self.at);
                self.phase += 1;
                Tick::Retry("pressed again".into())
            }
            5 => {
                post_mouse(host, WM_LBUTTONUP, 0, self.at);
                self.phase += 1;
                Tick::Retry("released again".into())
            }
            _ => Tick::Done,
        }
    }

    /// Moves onto the element, waits for it to stand still, and presses and releases the right
    /// button there.
    fn right_click(&mut self, host: &Host, target: &str) -> Tick {
        if self.phase >= 2 {
            post_mouse(host, WM_RBUTTONUP, 0, self.at);
            return Tick::Done;
        }
        let first = self.phase == 0;
        let found = match self.call(|| host.script(&locate(target, first))) {
            None => return Tick::Busy,
            Some(Err(e)) => return Tick::Fail(e),
            Some(Ok(Value::Null)) => return Tick::Retry(format!("no element {target}")),
            Some(Ok(at)) => at,
        };
        let dpr = found["dpr"].as_f64().unwrap_or(1.0);
        let at = (
            (found["x"].as_f64().unwrap_or(0.0) * dpr).round() as i32,
            (found["y"].as_f64().unwrap_or(0.0) * dpr).round() as i32,
        );
        if first || at != self.at {
            self.at = at;
            post_mouse(host, WM_MOUSEMOVE, 0, self.at);
            self.phase = 1;
            return Tick::Retry(format!("moving onto {target}"));
        }
        post_mouse(host, WM_RBUTTONDOWN, MK_RBUTTON, self.at);
        self.phase = 2;
        Tick::Retry("pressed".into())
    }

    /// Presses on `from` (as `click` does), moves onto `to` in four steps a poll apart with the
    /// button held, and releases there.
    fn drag_to(&mut self, host: &Host, from: &str, to: &str) -> Tick {
        const MOVES: u32 = 4;
        match self.phase {
            0 | 1 => self.click(host, from, 0, 0),
            2 => {
                // Scrolled into view: the press is held, so the source may move away.
                let found = match self.call(|| host.script(&locate(to, true))) {
                    None => return Tick::Busy,
                    Some(Err(e)) => return Tick::Fail(e),
                    Some(Ok(Value::Null)) => return Tick::Retry(format!("no element {to}")),
                    Some(Ok(at)) => at,
                };
                let dpr = found["dpr"].as_f64().unwrap_or(1.0);
                self.goal = (
                    (found["x"].as_f64().unwrap_or(0.0) * dpr).round() as i32,
                    (found["y"].as_f64().unwrap_or(0.0) * dpr).round() as i32,
                );
                self.start = self.at;
                self.phase += 1;
                Tick::Retry("found the target".into())
            }
            n if n < 3 + MOVES => {
                let step = (n - 2) as i32;
                let moves = MOVES as i32;
                self.at = (
                    self.start.0 + (self.goal.0 - self.start.0) * step / moves,
                    self.start.1 + (self.goal.1 - self.start.1) * step / moves,
                );
                post_mouse(host, WM_MOUSEMOVE, MK_LBUTTON, self.at);
                self.phase += 1;
                Tick::Retry("dragging".into())
            }
            _ => {
                post_mouse(host, WM_LBUTTONUP, 0, self.at);
                Tick::Done
            }
        }
    }

    /// Presses on the element (as `click` does) and moves right in four steps, a poll apart,
    /// with the button held.
    fn drag(&mut self, host: &Host, target: &str, dx: i32) -> Tick {
        const MOVES: u32 = 4;
        match self.phase {
            0 | 1 => self.click(host, target, 0, 0),
            n if n < 2 + MOVES => {
                let dpr_dx = (f64::from(dx) * self.dpr / f64::from(MOVES)).round() as i32;
                self.at.0 += dpr_dx;
                post_mouse(host, WM_MOUSEMOVE, 0x0001, self.at);
                self.phase += 1;
                Tick::Retry("dragging".into())
            }
            _ => Tick::Done,
        }
    }

    fn type_text(&mut self, host: &Host, target: &str, text: &str) -> Tick {
        let key = |kind: &str| {
            json!({
                "type": kind, "key": "Enter", "code": "Enter",
                "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13,
            })
        };
        let result = match self.phase {
            0..=3 => match self.click(host, target, 0, 0) {
                Tick::Done => {
                    self.phase = 4;
                    return Tick::Retry("clicked".into());
                }
                other => return other,
            },
            // The click focused the field: select its text to type over it.
            4 => {
                let selector = serde_json::to_string(target).expect("a string serializes");
                let js = format!(
                    "(() => {{ const e = document.activeElement; \
                     if (!e || e.dataset.feId !== {selector}) return false; e.select(); return true; }})()"
                );
                match self.call(|| host.script(&js)) {
                    Some(Ok(Value::Bool(false))) => {
                        return Tick::Retry(format!("{target} has no focus"));
                    }
                    other => other,
                }
            }
            5 => self.call(|| host.devtools("Input.insertText", &json!({"text": text}))),
            6 => self.call(|| host.devtools("Input.dispatchKeyEvent", &key("keyDown"))),
            _ => self.call(|| host.devtools("Input.dispatchKeyEvent", &key("keyUp"))),
        };
        match result {
            None => Tick::Busy,
            Some(Err(e)) => Tick::Fail(e),
            Some(Ok(_)) if self.phase >= 7 => Tick::Done,
            Some(Ok(_)) => {
                self.phase += 1;
                Tick::Busy
            }
        }
    }

    /// The main viewport's centre moved by `dx`, `dy` CSS pixels, in window pixels (an
    /// `Err` tick while it is not found yet). Passes the step when viewports are off.
    fn viewport_point(&mut self, host: &Host, dx: i32, dy: i32) -> Result<(i32, i32), Tick> {
        if !host.viewports.enabled() {
            return Err(Tick::Done);
        }
        match self.call(|| host.script(&locate("viewport:main", false))) {
            None => Err(Tick::Busy),
            Some(Err(e)) => Err(Tick::Fail(e)),
            Some(Ok(Value::Null)) => Err(Tick::Retry("no viewport on the page".into())),
            Some(Ok(found)) => {
                let dpr = found["dpr"].as_f64().unwrap_or(1.0);
                let x = found["x"].as_f64().unwrap_or(0.0) + f64::from(dx);
                let y = found["y"].as_f64().unwrap_or(0.0) + f64::from(dy);
                Ok(((x * dpr).round() as i32, (y * dpr).round() as i32))
            }
        }
    }

    fn viewport(&mut self, host: &mut Host, map: &str) -> Tick {
        let renderer = host.viewports.renderer();
        if !host.viewports.enabled() {
            return Tick::Done;
        }
        if renderer == "unavailable" {
            return Tick::Fail("the renderer did not start (see the log)".into());
        }
        let (file, image) = match host.viewports.capture("main", &host.model) {
            Err(e) => return Tick::Fail(e),
            Ok(None) => return Tick::Retry(format!("nothing rendered yet (renderer {renderer})")),
            Ok(Some(shot)) => shot,
        };
        if !file.ends_with(map) {
            return Tick::Retry(format!("it shows {}", file.display()));
        }
        let colours: std::collections::HashSet<&[u8]> = image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| &c[..])
            .take(1 << 20)
            .collect();
        if colours.len() < 16 {
            return Tick::Retry(format!(
                "a {}x{} frame of {} colours",
                image.width,
                image.height,
                colours.len()
            ));
        }
        let name = format!(
            "{}-viewport.png",
            self.report
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
        );
        match image.save_png(&self.report.with_file_name(name)) {
            Ok(()) => Tick::Done,
            Err(e) => Tick::Fail(e.to_string()),
        }
    }

    fn save_screenshot(&mut self, result: &Value) -> Result<(), BoxError> {
        let png = base64::engine::general_purpose::STANDARD
            .decode(result["data"].as_str().ok_or("no screenshot data")?)?;
        let path = self.report.with_extension("png");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, png)?;
        self.screenshot = Some(path);
        Ok(())
    }

    /// Writes the report; returns the exit code (0: every step passed).
    pub(crate) fn finish(self, host: &Host) -> Result<i32, BoxError> {
        let passed = !self.failed && self.index >= self.steps.len();
        let mut steps = self.results;
        if !passed && !self.failed {
            let what = self.steps.get(self.index).map_or("", Step::what);
            steps.push(json!({
                "step": what, "ok": false,
                "error": format!("the window closed first ({})", self.waiting_on.unwrap_or_default()),
            }));
        }
        let report = json!({
            "passed": passed,
            "webview2": host.webview2_version,
            "steps": steps,
            "screenshot": self.screenshot,
            "page_after_failure": self.diagnosis,
        });
        if let Some(dir) = self.report.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.report, format!("{:#}\n", report))?;
        println!(
            "fe-editor --auto: {} ({} steps); report written to {}",
            if passed { "passed" } else { "FAILED" },
            self.steps.len(),
            self.report.display()
        );
        Ok(if passed { 0 } else { 1 })
    }
}
