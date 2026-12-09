// The editor's window: toolbar, the dock (viewport, outliner, details, content, output log, a
// panel per document opened that is not a map), status bar. The core holds every piece of
// document state; this keeps only view state (which document is showing, which map is the
// level, what Details shows, the file chosen in Content, the log of notices, the dock's layout).

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { FileEntry } from "../../schema/ipc";
import { Dock, resetDockLayout, showDockPanel } from "./dock/Dock.tsx";
import { FIXED_PANELS, isMap } from "./dock/layout.ts";
import { type Notice, useClient, useEditorState } from "./editor.ts";
import { RecoveryBanner } from "./FileNotices.tsx";
import { ask, confirmDanger, DialogHost, type MenuEntry } from "./kit/index.ts";
import type { MenuBarMenu } from "./MenuBar.tsx";
import { copied, copySelected, cutSelected, deleteSelected, duplicateSelected, onClipboard, pasteInto, selectedEntities } from "./outliner/commands.ts";
import { baseName, errorText, shortenPaths } from "./text.ts";
import { Toolbar } from "./Toolbar.tsx";
import { setViewportClient } from "./viewports.ts";
import { type DetailsFocus, type LogEntry, type Workbench, WorkbenchContext } from "./workbench.ts";

/** Notices the log keeps. */
const LOG_LIMIT = 1000;

export function App() {
  const client = useClient();
  const state = useEditorState();
  const [active, setActive] = useState<number | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const started = useRef(false);

  const [log, setLog] = useState<LogEntry[]>([]);
  const [files, setFiles] = useState<FileEntry[] | null>(null);
  const [engineFiles, setEngineFiles] = useState<FileEntry[]>([]);
  const [folders, setFolders] = useState<readonly string[]>([]);

  const report = useCallback((text: string, error = false) => {
    setNotice({ text, error });
    const time = clockTime(new Date());
    setLog((old) => [...old.slice(-(LOG_LIMIT - 1)), { n: (old.at(-1)?.n ?? 0) + 1, time, text, error }]);
  }, []);
  /** Runs a request, turning a refusal into an error notice (and `undefined`). */
  const attempt = useCallback(
    async <T,>(work: () => Promise<T>): Promise<T | undefined> => {
      try {
        return await work();
      } catch (e) {
        report(errorText(e), true);
        return undefined;
      }
    },
    [report],
  );

  useEffect(() => {
    if (started.current) {
      return;
    }
    started.current = true;
    client.onError((e) => report(errorText(e), true));
    client.onNotice((text, error) => report(text, error));
    client.hello().catch((e: unknown) => setFailed(errorText(e)));
  }, [client, report]);

  const assets = useMemo(() => (files === null ? null : [...files, ...engineFiles]), [files, engineFiles]);
  const refreshFiles = useCallback(async () => {
    const listing = await attempt(() => client.files());
    setFiles(listing?.files ?? []);
    setEngineFiles(listing?.engine ?? []);
    setFolders(listing?.folders ?? []);
    return listing?.files ?? [];
  }, [attempt, client]);
  // Files added, removed or renamed outside the editor.
  useEffect(() => client.onFilesChanged(() => void refreshFiles()), [client, refreshFiles]);
  // Listed once connected (requests wait for hello); the Content panel and pickers refresh it.
  const connected = state !== null;
  useEffect(() => {
    if (connected) void refreshFiles();
  }, [connected, refreshFiles]);

  // The tab showing: the active document while it is open, else the last one opened.
  const documents = useMemo(() => (state === null ? [] : [...state.documents.values()]), [state]);
  const shown = state?.documents.get(active ?? -1) ?? documents.at(-1) ?? null;
  // The level: the map opened or chosen last while it stays open, else the last open map. A map
  // that opens (from Content, a recovery, another UI's request) becomes the level.
  const [level, setLevel] = useState<number | null>(null);
  const [focus, setFocus] = useState<DetailsFocus | null>(null);
  // The file chosen in Content, which Details shows, and the files open for Details alone.
  const [chosen, setChosen] = useState<string | null>(null);
  const [tabless, setTabless] = useState<ReadonlySet<string>>(new Set());
  const seen = useRef(new Map<number, string>());
  useEffect(() => {
    const opened = documents.filter((d) => !seen.current.has(d.doc));
    const open = new Set(documents.map((d) => d.doc));
    const closed = [...seen.current].filter(([doc]) => !open.has(doc)).map(([, file]) => file);
    seen.current = new Map(documents.map((d) => [d.doc, d.file]));
    const newest = opened.filter((d) => isMap(d.file)).at(-1);
    if (newest !== undefined) setLevel(newest.doc);
    // A file closed is not tabless any more: opened again, it is opened on purpose or chosen.
    if (closed.length > 0) setTabless((old) => without(old, closed));
  }, [documents]);
  const map = state?.documents.has(level ?? -1) ? level : (documents.filter((d) => isMap(d.file)).at(-1)?.doc ?? null);
  // The latest state for callbacks that outlive a render (`choose` awaits the core).
  const latest = useRef({ state, chosen, tabless });
  latest.current = { state, chosen, tabless };
  const choose = useCallback(
    async (file: string | null) => {
      const before = latest.current.chosen;
      if (file === before) return;
      setChosen(file);
      // The file chosen before, open for Details alone, closes again unless it has changes.
      const left = before === null ? undefined : [...(latest.current.state?.documents.values() ?? [])].find((d) => d.file === before);
      if (left !== undefined && !left.dirty && latest.current.tabless.has(left.file)) void attempt(() => client.close(left.doc));
      if (file === null || isMap(file)) return;
      const already = [...(latest.current.state?.documents.values() ?? [])].find((d) => d.file === file);
      if (already !== undefined) {
        setActive(already.doc);
        return;
      }
      setTabless((old) => new Set(old).add(file));
      const doc = await attempt(() => client.open(file));
      if (doc === undefined) setTabless((old) => without(old, [file]));
      else if (latest.current.chosen === file) setActive(doc);
    },
    [attempt, client],
  );
  // Choosing in the Outliner or a viewport shows the level in Details again.
  const focusLevel = useCallback(
    (next: DetailsFocus | null) => {
      void choose(null);
      setFocus(next);
    },
    [choose],
  );
  // A click in a viewport changed a map's selection: Details shows the selection, as after a
  // click in the Outliner.
  useEffect(() => client.onPicked((doc) => focusLevel({ doc, key: "selection", show: "selection" })), [client, focusLevel]);
  // The viewports' places go to the core once it has said welcome.
  useEffect(() => {
    if (!connected) return;
    setViewportClient(client);
    return () => setViewportClient(null);
  }, [client, connected]);

  const open = useCallback(
    async (file: string) => {
      // Opened on purpose: an asset gets its tab, a map becomes the level that Details shows.
      setTabless((old) => without(old, [file]));
      if (isMap(file) && latest.current.chosen === file) setChosen(null);
      const doc = await attempt(() => client.open(file));
      if (doc !== undefined) {
        setActive(doc);
        // An open map opened again becomes the level too.
        if (isMap(file)) setLevel(doc);
      }
    },
    [attempt, client],
  );

  const undo = useCallback(async () => {
    const label = await attempt(() => client.undo());
    if (label) report(`Undid ${label}`);
  }, [attempt, client, report]);
  const redo = useCallback(async () => {
    const label = await attempt(() => client.redo());
    if (label) report(`Redid ${label}`);
  }, [attempt, client, report]);
  const save = useCallback(async () => {
    if (shown === null) return;
    commitEdits();
    const saved = await attempt(async () => {
      await client.save(shown.doc);
      return true;
    });
    if (saved) report(`Saved ${baseName(shown.file)}`);
  }, [attempt, client, report, shown]);
  const saveAll = useCallback(async () => {
    commitEdits();
    const docs = await attempt(() => client.saveAll());
    if (docs !== undefined) {
      report(docs.length === 1 ? "Saved 1 file" : `Saved ${docs.length} files`);
    }
  }, [attempt, client, report]);

  // Delete and duplicate the level's selected placements and lights (the Edit menu, Delete and
  // Ctrl+D, also from a viewport, whose host passes the keys on).
  const levelRef = useRef(map);
  levelRef.current = map;
  const deleteSelection = useCallback(async () => {
    const level = levelRef.current;
    const selection = latest.current.state?.selection ?? [];
    if (level === null || selectedEntities(selection, level).length === 0) return;
    await deleteSelected(client, attempt, level, selection);
  }, [attempt, client]);
  const duplicateSelection = useCallback(async () => {
    const level = levelRef.current;
    const st = latest.current.state;
    const d = level === null ? undefined : st?.documents.get(level);
    if (level === null || d === undefined || st == null) return;
    await duplicateSelected(client, attempt, level, d.root as never, st.selection);
  }, [attempt, client]);
  // Cut, copy and paste: the editor's clipboard (any map of this session). Each is true when
  // it did something, so a shortcut with nothing to do is left to the page.
  const clipboard = useSyncExternalStore(onClipboard, copied);
  const levelRoot = () => {
    const level = levelRef.current;
    const st = latest.current.state;
    const d = level === null ? undefined : st?.documents.get(level);
    return level === null || d === undefined || st == null ? null : { level, root: d.root as never, selection: st.selection };
  };
  const copySelection = useCallback(() => {
    const at = levelRoot();
    const done = at !== null && copySelected(at.level, at.root, at.selection);
    if (done) report("Copied");
    return done;
  }, [report]);
  const cutSelection = useCallback(async () => {
    const at = levelRoot();
    return at !== null && (await cutSelected(client, attempt, at.level, at.root, at.selection));
  }, [attempt, client]);
  const pasteSelection = useCallback(async () => {
    const at = levelRoot();
    return at !== null && (await pasteInto(client, attempt, at.level, at.root));
  }, [attempt, client]);

  // Shortcuts. In a text field, Ctrl+Z and Ctrl+Y (and Delete) belong to the field.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const inField = e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement;
      if (e.key === "Delete" && !inField && !e.ctrlKey && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        void deleteSelection();
        return;
      }
      if (!e.ctrlKey || e.altKey) return;
      const key = e.key.toLowerCase();
      const entities = () => {
        const level = levelRef.current;
        return level !== null && selectedEntities(latest.current.state?.selection ?? [], level).length > 0;
      };
      if (key === "d" && !inField && !e.shiftKey) {
        e.preventDefault();
        void duplicateSelection();
      } else if ((key === "c" || key === "x") && !inField && !e.shiftKey && entities()) {
        // With no placement or light selected, the page keeps Ctrl+C (copying its text).
        e.preventDefault();
        if (key === "c") copySelection();
        else void cutSelection();
      } else if (key === "v" && !inField && !e.shiftKey && copied() !== null) {
        e.preventDefault();
        void pasteSelection();
      } else if (key === "s") {
        e.preventDefault();
        void (e.shiftKey ? saveAll() : save());
      } else if (!inField && key === "z" && !e.shiftKey) {
        e.preventDefault();
        void undo();
      } else if (!inField && (key === "y" || (key === "z" && e.shiftKey))) {
        e.preventDefault();
        void redo();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [save, saveAll, undo, redo, deleteSelection, duplicateSelection, copySelection, cutSelection, pasteSelection]);

  const close = useCallback(
    async (doc: number) => {
      const d = state?.documents.get(doc);
      if (d?.dirty) {
        const name = baseName(d.file);
        const choice = await ask({
          title: `Close ${name}`,
          body: <p>{name} has unsaved changes.</p>,
          buttons: [
            { label: "Cancel", value: "cancel", id: "cancel" },
            { label: "Close without saving", value: "discard", kind: "danger", id: "discard" },
            { label: "Save and close", value: "save", kind: "primary", id: "save" },
          ],
          cancel: "cancel",
        });
        if (choice === "cancel") return;
        if (choice === "save") {
          commitEdits();
          const saved = await attempt(async () => {
            await client.save(doc);
            return true;
          });
          if (!saved) return;
        }
      }
      await attempt(() => client.close(doc));
    },
    [attempt, client, state],
  );
  const clearLog = useCallback(() => setLog([]), []);
  const reload = useCallback(
    async (doc: number) => {
      const file = state?.documents.get(doc)?.file;
      const done = await attempt(async () => {
        await client.reload(doc);
        return true;
      });
      if (done && file !== undefined) report(`Reloaded ${baseName(file)} from disk`);
    },
    [attempt, client, report, state],
  );
  const keepChanges = useCallback((doc: number) => void attempt(() => client.keepChanges(doc)), [attempt, client]);
  const recovery = state?.recovery ?? [];
  const recover = useCallback(async () => {
    const docs = await attempt(() => client.recover(recovery.map((e) => e.file)));
    if (docs !== undefined) {
      report(docs.length === 1 ? "Recovered 1 file: unsaved, undo shows the saved version" : `Recovered ${docs.length} files: unsaved, undo shows the saved versions`);
      const last = docs.at(-1);
      if (last !== undefined) setActive(last);
    }
  }, [attempt, client, recovery, report]);
  const discardRecovery = useCallback(async () => {
    const sure = await confirmDanger(
      "Discard recovered changes",
      <p>Throw away the unsaved changes the last session left? This cannot be undone.</p>,
      "Discard",
    );
    if (!sure) return;
    const done = await attempt(async () => {
      await client.discardRecovery();
      return true;
    });
    if (done) report("Discarded the recovered changes");
  }, [attempt, client, report]);
  // The window is closing with unsaved changes: ask here, then quit (or stay open).
  const askingClose = useRef(false);
  useEffect(
    () =>
      client.onConfirmClose(async (closing) => {
        if (askingClose.current) return;
        askingClose.current = true;
        const choice = await ask({
          title: "Close the editor",
          body: (
            <>
              <p>Save changes before closing?</p>
              <ul>
                {closing.map((f) => (
                  <li key={f}>{baseName(f)}</li>
                ))}
              </ul>
            </>
          ),
          buttons: [
            { label: "Cancel", value: "cancel", id: "cancel" },
            { label: "Close without saving", value: "discard", kind: "danger", id: "discard" },
            { label: "Save and close", value: "save", kind: "primary", id: "save" },
          ],
          cancel: "cancel",
        });
        askingClose.current = false;
        if (choice === "cancel") return;
        commitEdits();
        await attempt(() => client.quit(choice === "save"));
      }),
    [client, attempt],
  );

  // The content browser moved or deleted files: the choice and the tabless files follow.
  const filesMoved = useCallback((moves: readonly [string, string | null][]) => {
    const to = new Map(moves);
    const follow = (file: string) => (to.has(file) ? (to.get(file) ?? null) : file);
    setChosen((old) => (old === null ? null : follow(old)));
    setTabless((old) => new Set([...old].map(follow).filter((f): f is string => f !== null)));
  }, []);

  const workbench = useMemo<Workbench>(
    () => ({
      documents,
      selection: state?.selection ?? [],
      shown: shown?.doc ?? null,
      setShown: setActive,
      attempt,
      open: (file) => void open(file),
      files,
      assets,
      folders,
      refreshFiles,
      filesMoved,
      close: (doc) => void close(doc),
      log,
      clearLog,
      disk: state?.disk ?? [],
      reload: (doc) => void reload(doc),
      keepChanges,
      map,
      showMap: setLevel,
      focus,
      setFocus: focusLevel,
      renderer: state?.renderer ?? { state: "idle" },
      chosen,
      choose: (file) => void choose(file),
      tabless,
    }),
    [documents, state?.selection, shown?.doc, attempt, open, files, assets, folders, refreshFiles, filesMoved, close, log, clearLog, state?.disk, reload, keepChanges, map, focus, focusLevel, state?.renderer, chosen, choose, tabless],
  );

  if (failed !== null) {
    return <p className="no-host">The editor core refused this UI: {failed}</p>;
  }
  if (state === null) {
    return <p className="no-host">Connecting to the editor core...</p>;
  }
  const dirty = documents.filter((d) => d.dirty).length;
  const menus = menuBar({
    state,
    shown,
    dirty,
    level: map,
    files: files ?? [],
    open: (file) => void open(file),
    save: () => void save(),
    saveAll: () => void saveAll(),
    close: (doc) => void close(doc),
    exit: () => void attempt(() => client.closeWindow()),
    undo: () => void undo(),
    redo: () => void redo(),
    duplicate: () => void duplicateSelection(),
    remove: () => void deleteSelection(),
    cut: () => void cutSelection(),
    copy: () => void copySelection(),
    paste: () => void pasteSelection(),
    canPaste: clipboard !== null,
    select: (items) => {
      void attempt(() => client.execute("selection.set", { items }));
      if (map !== null) focusLevel({ doc: map, key: "selection", show: "selection" });
    },
    deselect: () => void attempt(() => client.execute("selection.clear", {})),
  });
  return (
    <WorkbenchContext value={workbench}>
      <div className={recovery.length > 0 ? "shell with-banner" : "shell"}>
        <Toolbar
          state={state}
          canSave={shown?.dirty ?? false}
          dirty={dirty}
          onUndo={undo}
          onRedo={redo}
          onSave={save}
          onSaveAll={saveAll}
          menus={menus}
        />
        {recovery.length > 0 && (
          <RecoveryBanner entries={recovery} onRecover={() => void recover()} onDiscard={() => void discardRecovery()} />
        )}
        <main className="workspace">
          <Dock />
        </main>
        <footer className="status" data-fe-id="status">
          <span
            className={notice?.error ? "status-text error" : "status-text"}
            data-fe-id="status:notice"
            title={notice?.text}
          >
            {notice === null ? "Ready" : shortenPaths(notice.text)}
          </span>
          <span className="status-counts">
            {documents.length} open, {dirty} unsaved
          </span>
        </footer>
      </div>
      <DialogHost />
    </WorkbenchContext>
  );
}

interface MenuActions {
  state: NonNullable<ReturnType<typeof useEditorState>>;
  shown: { doc: number; file: string; dirty: boolean } | null;
  dirty: number;
  level: number | null;
  files: readonly FileEntry[];
  open: (file: string) => void;
  save: () => void;
  saveAll: () => void;
  close: (doc: number) => void;
  exit: () => void;
  undo: () => void;
  redo: () => void;
  duplicate: () => void;
  remove: () => void;
  cut: () => void;
  copy: () => void;
  paste: () => void;
  canPaste: boolean;
  select: (items: { doc: number; path: string }[]) => void;
  deselect: () => void;
}

/** The menu bar's menus, from the state and the app's commands. */
function menuBar(a: MenuActions): MenuBarMenu[] {
  const item = (id: string, label: string, onSelect: () => void, more: { shortcut?: string; disabled?: boolean; danger?: boolean } = {}): MenuEntry => ({
    kind: "item",
    id,
    label,
    onSelect,
    ...more,
  });
  const maps = a.files.filter((f) => isMap(f.path));
  const levelDoc = a.level === null ? undefined : a.state.documents.get(a.level);
  const everything = levelDoc === undefined ? [] : levelEntities(levelDoc.doc, levelDoc.root);
  const chosen = a.level === null ? 0 : selectedEntities(a.state.selection, a.level).length;
  return [
    {
      id: "file",
      label: "File",
      entries: [
        {
          kind: "submenu",
          id: "open-map",
          label: "Open map",
          disabled: maps.length === 0,
          entries: maps.map((f) => item(f.name, f.name, () => a.open(f.path))),
        },
        { kind: "separator" },
        item("save", a.shown === null ? "Save" : `Save ${baseName(a.shown.file)}`, a.save, { shortcut: "Ctrl+S", disabled: !(a.shown?.dirty ?? false) }),
        item("save-all", "Save all", a.saveAll, { shortcut: "Ctrl+Shift+S", disabled: a.dirty === 0 }),
        { kind: "separator" },
        item("close", a.shown === null ? "Close" : `Close ${baseName(a.shown.file)}`, () => a.shown !== null && a.close(a.shown.doc), { disabled: a.shown === null }),
        { kind: "separator" },
        item("exit", "Exit", a.exit),
      ],
    },
    {
      id: "edit",
      label: "Edit",
      entries: [
        item("undo", a.state.undo === null ? "Undo" : `Undo ${a.state.undo}`, a.undo, { shortcut: "Ctrl+Z", disabled: a.state.undo === null }),
        item("redo", a.state.redo === null ? "Redo" : `Redo ${a.state.redo}`, a.redo, { shortcut: "Ctrl+Y", disabled: a.state.redo === null }),
        { kind: "separator" },
        item("cut", "Cut", a.cut, { shortcut: "Ctrl+X", disabled: chosen === 0 }),
        item("copy", "Copy", a.copy, { shortcut: "Ctrl+C", disabled: chosen === 0 }),
        item("paste", "Paste", a.paste, { shortcut: "Ctrl+V", disabled: !a.canPaste || a.level === null }),
        item("duplicate", "Duplicate", a.duplicate, { shortcut: "Ctrl+D", disabled: chosen === 0 }),
        item("delete", "Delete", a.remove, { shortcut: "Delete", disabled: chosen === 0, danger: true }),
      ],
    },
    {
      id: "select",
      label: "Select",
      entries: [
        item("all", "Select all placements and lights", () => a.select(everything), { disabled: everything.length === 0 }),
        item("none", "Deselect all", a.deselect, { disabled: a.state.selection.length === 0 }),
      ],
    },
    {
      id: "window",
      label: "Window",
      entries: [
        ...FIXED_PANELS.map((p) => item(p.id, p.title, () => showDockPanel(p.id))),
        { kind: "separator" },
        item("reset-layout", "Reset layout", resetDockLayout),
      ],
    },
    {
      id: "help",
      label: "Help",
      entries: [item("shortcuts", "Keyboard shortcuts", showShortcuts), item("about", "About FatEngine Editor", showAbout)],
    },
  ];
}

/** The level's placements and lights, as selection items. */
function levelEntities(doc: number, root: unknown): { doc: number; path: string }[] {
  const settings = (root as { settings?: { scenes?: unknown[]; lighting?: { lights?: unknown[] } } } | null)?.settings;
  const scenes = (Array.isArray(settings?.scenes) ? settings.scenes : []).map((_, i) => `/settings/scenes/${i}`);
  const lights = (Array.isArray(settings?.lighting?.lights) ? settings.lighting.lights : []).map((_, i) => `/settings/lighting/lights/${i}`);
  return [...scenes, ...lights].map((path) => ({ doc, path }));
}

const SHORTCUTS: [string, string][] = [
  ["Ctrl+S", "Save"],
  ["Ctrl+Shift+S", "Save all"],
  ["Ctrl+Z", "Undo"],
  ["Ctrl+Y, Ctrl+Shift+Z", "Redo"],
  ["Click", "Select (in a viewport or the Outliner)"],
  ["Delete, Ctrl+D", "Delete or duplicate the selected placements and lights"],
  ["Ctrl+X, Ctrl+C, Ctrl+V", "Cut, copy or paste placements and lights (into any map)"],
  ["F2, double-click", "Rename in the Outliner"],
  ["Ctrl+click, Shift+click", "Add to the selection, select a run"],
  ["F", "Frame the selection, or the whole map"],
  ["Right drag, WASD QE", "Look and fly"],
  ["Alt+left drag", "Orbit"],
  ["Middle drag", "Pan"],
  ["Wheel, Alt+right drag", "Dolly"],
  ["Double-click in Content", "Open a file (a map as the level)"],
];

function showShortcuts() {
  void ask({
    title: "Keyboard shortcuts",
    body: (
      <table className="shortcuts">
        <tbody>
          {SHORTCUTS.map(([keys, what]) => (
            <tr key={keys}>
              <td className="shortcut-keys">{keys}</td>
              <td>{what}</td>
            </tr>
          ))}
        </tbody>
      </table>
    ),
    buttons: [{ label: "Close", value: null, kind: "primary", id: "close" }],
    cancel: null,
  });
}

function showAbout() {
  const chrome = /Edg\/([\d.]+)/.exec(navigator.userAgent)?.[1] ?? /Chrome\/([\d.]+)/.exec(navigator.userAgent)?.[1] ?? "unknown";
  void ask({
    title: "About FatEngine Editor",
    body: (
      <>
        <p>FatEngine Editor: a Rust core with this web UI, rendering through the engine's own renderer.</p>
        <p className="dim">WebView2 {chrome}</p>
      </>
    ),
    buttons: [{ label: "Close", value: null, kind: "primary", id: "close" }],
    cancel: null,
  });
}

/** `set` without `items`. */
function without(set: ReadonlySet<string>, items: readonly string[]): ReadonlySet<string> {
  if (!items.some((i) => set.has(i))) return set;
  const next = new Set(set);
  for (const i of items) next.delete(i);
  return next;
}

/** HH:MM:SS, whatever the locale. */
function clockTime(d: Date): string {
  return [d.getHours(), d.getMinutes(), d.getSeconds()].map((n) => String(n).padStart(2, "0")).join(":");
}

/** Commits the value being typed (fields commit on blur) before a save. */
function commitEdits() {
  if (document.activeElement instanceof HTMLInputElement) {
    document.activeElement.blur();
  }
}
