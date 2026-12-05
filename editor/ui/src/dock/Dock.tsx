// The editor's workspace: one dockview instance holding the fixed panels (Content, Viewport,
// Output Log) and a panel per open document. Panels can be dragged, tabbed, split and floated;
// the layout is saved in the WebView2 profile and restored on the next run (Reset layout
// rebuilds the default). Which documents have panels follows the core (see layout.ts).

import "dockview-react/dist/styles/dockview.css";
import "./dock.css";

import { type DockviewApi, DockviewReact, type DockviewReadyEvent, type IDockviewPanelHeaderProps, type IDockviewPanelProps, themeDark } from "dockview-react";
import { useEffect, useState } from "react";
import { DiskNotice } from "../FileNotices.tsx";
import { FileList } from "../FileList.tsx";
import { DocumentInspector } from "../inspector/DocumentInspector.tsx";
import { baseName } from "../text.ts";
import { useWorkbench } from "../workbench.ts";
import { LogPanel } from "./LogPanel.tsx";
import { ViewportPanel } from "./ViewportPanel.tsx";
import { DEFAULT_SIZES, docOfPanel, docPanelId, FIXED_PANELS, type FixedPanelId, LAYOUT_KEY, loadLayout, reconcile } from "./layout.ts";

const theme = { ...themeDark, name: "fe", className: "dockview-theme-dark dockview-theme-fe" };

/** The dock's API while it is mounted, for the toolbar's Reset layout. */
let current: { api: DockviewApi; reset: () => void } | null = null;

export function resetDockLayout() {
  current?.reset();
}

function ContentPanel() {
  const wb = useWorkbench();
  return (
    <div className="dock-panel">
      <FileList documents={wb.documents} files={wb.files} onOpen={wb.open} onRefresh={wb.refreshFiles} />
    </div>
  );
}

function DocumentPanel({ params }: IDockviewPanelProps<{ doc: number }>) {
  const wb = useWorkbench();
  const document = wb.documents.find((d) => d.doc === params.doc);
  const conflict = wb.disk.find((c) => c.doc === params.doc);
  return (
    <div className="dock-panel">
      {document !== undefined && conflict !== undefined && (
        <DiskNotice
          conflict={conflict}
          document={document}
          onReload={() => wb.reload(document.doc)}
          onKeep={() => wb.keepChanges(document.doc)}
          onClose={() => wb.close(document.doc)}
        />
      )}
      {document !== undefined && <DocumentInspector key={document.doc} document={document} selection={wb.selection} attempt={wb.attempt} />}
    </div>
  );
}

function OutputLogPanel() {
  return (
    <div className="dock-panel">
      <LogPanel />
    </div>
  );
}

const COMPONENTS = { content: ContentPanel, document: DocumentPanel, log: OutputLogPanel, viewport: ViewportPanel };

/** A tab: the title, the unsaved mark, and for documents a close button that asks the core
 *  (the panel goes when the core has closed the document). Fixed panels have no close. */
function DockTab({ api }: IDockviewPanelHeaderProps) {
  const wb = useWorkbench();
  const doc = docOfPanel(api.id);
  const document = doc === null ? undefined : wb.documents.find((d) => d.doc === doc);
  return (
    <div
      className="dock-tab"
      data-fe-id={doc === null ? `panel:${api.id}` : `tab:${doc}`}
      data-fe-dirty={document?.dirty}
      title={document?.file ?? api.title}
    >
      <span className="dock-tab-title">{api.title}</span>
      {document?.dirty && <span className="dirty-mark" title="Unsaved changes" />}
      {doc !== null && (
        <button
          type="button"
          className="dock-tab-close"
          aria-label={`Close ${api.title ?? ""}`}
          title={document?.dirty ? "Close, discarding unsaved changes" : "Close"}
          onPointerDown={(e) => e.stopPropagation()}
          onClick={(e) => {
            e.stopPropagation();
            wb.close(doc);
          }}
        >
          <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
            <path d="M4 4l8 8M12 4l-8 8" fill="none" stroke="currentColor" strokeWidth="1.5" />
          </svg>
        </button>
      )}
    </div>
  );
}

function addFixed(api: DockviewApi, id: FixedPanelId) {
  const def = FIXED_PANELS.find((p) => p.id === id);
  if (def === undefined) return;
  if (id === "viewport") {
    // Right of the content list; mounted while hidden, so a tab switch keeps its camera.
    const content = api.getPanel("content");
    api.addPanel({
      id,
      component: id,
      title: def.title,
      renderer: "always",
      ...(content === undefined ? {} : { position: { referencePanel: content, direction: "right" as const } }),
    });
  } else if (id === "content") {
    const log = api.getPanel("log");
    api.addPanel({
      id,
      component: id,
      title: def.title,
      initialWidth: DEFAULT_SIZES.content,
      ...(log === undefined ? {} : { position: { referencePanel: log, direction: "left" as const } }),
    });
  } else {
    // Under the viewport (right of the content list without one).
    const viewport = api.getPanel("viewport");
    const content = api.getPanel("content");
    const position = viewport
      ? { referencePanel: viewport, direction: "below" as const }
      : content
        ? { referencePanel: content, direction: "right" as const }
        : undefined;
    api.addPanel({
      id,
      component: id,
      title: def.title,
      ...(position === undefined ? {} : { position }),
    });
  }
}

/** A new document panel joins the other documents; the first goes right of the viewport (above
 *  the log without one). */
function addDocument(api: DockviewApi, doc: number, file: string) {
  const sibling = api.panels.find((p) => docOfPanel(p.id) !== null);
  const viewport = api.getPanel("viewport");
  const log = api.getPanel("log");
  const position = sibling
    ? { referencePanel: sibling, direction: "within" as const }
    : viewport
      ? { referencePanel: viewport, direction: "right" as const }
      : log
        ? { referencePanel: log, direction: "above" as const }
        : undefined;
  api.addPanel({
    id: docPanelId(doc),
    component: "document",
    title: baseName(file),
    params: { doc },
    ...(position === undefined ? {} : { position }),
  });
  if (!sibling) {
    if (viewport) api.getPanel(docPanelId(doc))?.group.api.setSize({ width: DEFAULT_SIZES.documents });
    log?.group.api.setSize({ height: DEFAULT_SIZES.log });
  }
}

function buildDefault(api: DockviewApi) {
  api.clear();
  addFixed(api, "content");
  addFixed(api, "viewport");
  addFixed(api, "log");
  api.getPanel("content")?.group.api.setSize({ width: DEFAULT_SIZES.content });
  api.getPanel("log")?.group.api.setSize({ height: DEFAULT_SIZES.log });
}

export function Dock() {
  const wb = useWorkbench();
  const [api, setApi] = useState<DockviewApi | null>(null);

  const onReady = (e: DockviewReadyEvent) => {
    const saved = loadLayout(localStorage);
    let restored = false;
    if (saved !== null) {
      try {
        e.api.fromJSON(saved as Parameters<DockviewApi["fromJSON"]>[0]);
        restored = e.api.panels.length > 0;
      } catch {
        restored = false;
      }
    }
    if (!restored) buildDefault(e.api);
    setApi(e.api);
  };

  // Save the layout as it changes (debounced: a drag changes it every frame).
  useEffect(() => {
    if (api === null) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const sub = api.onDidLayoutChange(() => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        try {
          localStorage.setItem(LAYOUT_KEY, JSON.stringify(api.toJSON()));
        } catch {
          // A full or disabled storage only loses the layout.
        }
      }, 300);
    });
    return () => {
      clearTimeout(timer);
      sub.dispose();
    };
  }, [api]);

  // Activating a document's panel shows that document (for the toolbar's Save).
  const { setShown } = wb;
  useEffect(() => {
    if (api === null) return;
    const sub = api.onDidActivePanelChange(({ panel }) => {
      const doc = panel === undefined ? null : docOfPanel(panel.id);
      if (doc !== null) setShown(doc);
    });
    return () => sub.dispose();
  }, [api, setShown]);

  // The panels follow the core's open documents; titles follow their files.
  const docs = wb.documents.map((d) => `${d.doc}=${d.file}`).join("|");
  useEffect(() => {
    if (api === null) return;
    const sync = () => {
      const r = reconcile(
        api.panels.map((p) => p.id),
        wb.documents.map((d) => d.doc),
      );
      for (const id of r.remove) api.getPanel(id)?.api.close();
      for (const id of r.addFixed) addFixed(api, id);
      for (const doc of r.add) {
        const d = wb.documents.find((x) => x.doc === doc);
        if (d !== undefined) addDocument(api, doc, d.file);
      }
      for (const d of wb.documents) api.getPanel(docPanelId(d.doc))?.api.setTitle(baseName(d.file));
    };
    sync();
    current = {
      api,
      reset: () => {
        localStorage.removeItem(LAYOUT_KEY);
        buildDefault(api);
        sync();
      },
    };
    return () => {
      current = null;
    };
    // `docs` stands for wb.documents' ids and files: the panels change only when those do.
  }, [api, docs]);

  // Bring the shown document's panel forward (after opening a file, say).
  useEffect(() => {
    if (api === null || wb.shown === null) return;
    const panel = api.getPanel(docPanelId(wb.shown));
    if (panel !== undefined && !panel.api.isActive) panel.api.setActive();
  }, [api, wb.shown, docs]);

  return <DockviewReact className="dock" theme={theme} components={COMPONENTS} defaultTabComponent={DockTab} onReady={onReady} />;
}
