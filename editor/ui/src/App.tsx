// The editor's window: toolbar, file list, document tabs with the inspector, status bar.
// The core holds every piece of document state; this keeps only view state (which tab is
// showing, what is expanded).

import { useCallback, useEffect, useRef, useState } from "react";
import { DocumentTabs } from "./DocumentTabs.tsx";
import { type Notice, useClient, useEditorState } from "./editor.ts";
import { baseName, errorText, shortenPaths } from "./text.ts";
import { FileList } from "./FileList.tsx";
import { DocumentInspector } from "./inspector/DocumentInspector.tsx";
import { Toolbar } from "./Toolbar.tsx";

export function App() {
  const client = useClient();
  const state = useEditorState();
  const [active, setActive] = useState<number | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const started = useRef(false);

  const report = useCallback((text: string, error = false) => setNotice({ text, error }), []);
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
    client.hello().catch((e: unknown) => setFailed(errorText(e)));
  }, [client, report]);

  // The tab showing: the active document while it is open, else the last one opened.
  const documents = state === null ? [] : [...state.documents.values()];
  const shown = state?.documents.get(active ?? -1) ?? documents.at(-1) ?? null;

  const open = useCallback(
    async (file: string) => {
      const doc = await attempt(() => client.open(file));
      if (doc !== undefined) {
        setActive(doc);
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

  // Shortcuts. In a text field, Ctrl+Z and Ctrl+Y belong to the field.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!e.ctrlKey || e.altKey) return;
      const key = e.key.toLowerCase();
      const inField = e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement;
      if (key === "s") {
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
  }, [save, saveAll, undo, redo]);

  if (failed !== null) {
    return <p className="no-host">The editor core refused this UI: {failed}</p>;
  }
  if (state === null) {
    return <p className="no-host">Connecting to the editor core...</p>;
  }
  const dirty = documents.filter((d) => d.dirty).length;
  return (
    <div className="shell">
      <Toolbar
        state={state}
        canSave={shown?.dirty ?? false}
        dirty={dirty}
        onUndo={undo}
        onRedo={redo}
        onSave={save}
        onSaveAll={saveAll}
      />
      <FileList documents={documents} onOpen={open} attempt={attempt} />
      <main className="documents">
        <DocumentTabs
          documents={documents}
          shown={shown?.doc ?? null}
          onShow={setActive}
          onClose={(doc) => {
            const d = state.documents.get(doc);
            if (d?.dirty && !window.confirm(`Close ${baseName(d.file)} and discard its unsaved changes?`)) return;
            void attempt(() => client.close(doc));
          }}
        />
        {shown === null ? (
          <p className="empty">Open a file from the list to inspect and edit it.</p>
        ) : (
          <DocumentInspector key={shown.doc} document={shown} selection={state.selection} attempt={attempt} />
        )}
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
  );
}

/** Commits the value being typed (fields commit on blur) before a save. */
function commitEdits() {
  if (document.activeElement instanceof HTMLInputElement) {
    document.activeElement.blur();
  }
}
