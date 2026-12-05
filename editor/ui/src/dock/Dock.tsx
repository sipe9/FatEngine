// The editor's workspace: one dockview instance holding the fixed panels (Viewport, Outliner,
// Details, Content, Output Log) and a panel per open document that is not a map (maps are
// what the Viewport, Outliner and Details work on) and was opened on purpose (an asset chosen
// in Content opens for Details alone). Panels can be dragged, tabbed, split and
// floated; the layout is saved in the WebView2 profile and restored on the next run (Reset
// layout rebuilds the default). Which documents have panels follows the core (see layout.ts).

import "dockview-react/dist/styles/dockview.css";
import "./dock.css";

import { type DockviewApi, DockviewReact, type DockviewReadyEvent, type IDockviewPanelHeaderProps, type IDockviewPanelProps, themeDark } from "dockview-react";
import { useEffect, useState } from "react";
import { DiskNotice } from "../FileNotices.tsx";
import { FileList } from "../FileList.tsx";
import { DocumentInspector } from "../inspector/DocumentInspector.tsx";
import { baseName } from "../text.ts";
import { useWorkbench } from "../workbench.ts";
import { DetailsPanel } from "../outliner/Details.tsx";
import { OutlinerPanel } from "../outliner/Outliner.tsx";
import { LogPanel } from "./LogPanel.tsx";
import { ViewportPanel } from "./ViewportPanel.tsx";
import { DEFAULT_SIZES, docOfPanel, docPanelId, FIXED_PANELS, type FixedPanelId, isMap, LAYOUT_KEY, loadLayout, reconcile } from "./layout.ts";

const theme = { ...themeDark, name: "fe", className: "dockview-theme-dark dockview-theme-fe" };

/** The dock's API while it is mounted, for the toolbar's Reset layout. */
let current: { api: DockviewApi; reset: () => void } | null = null;

export function resetDockLayout() {
  current?.reset();
}

/** Brings a panel forward (the Window menu). */
export function showDockPanel(id: string) {
  current?.api.getPanel(id)?.api.setActive();
}

function ContentPanel() {
  const wb = useWorkbench();
  return (
    <div className="dock-panel">
      <FileList
        documents={wb.documents}
        files={wb.files}
        chosen={wb.chosen}
        onChoose={wb.choose}
        onOpen={wb.open}
        onRefresh={wb.refreshFiles}
      />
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

const COMPONENTS = {
  content: ContentPanel,
  document: DocumentPanel,
  log: OutputLogPanel,
  viewport: ViewportPanel,
  outliner: OutlinerPanel,
  details: DetailsPanel,
};

/** The panels that work on the level map: activating one makes it the document Save acts on. */
const LEVEL_PANELS: readonly string[] = ["viewport", "outliner", "details"];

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

/** Where a fixed panel goes, relative to the others already there: the viewport on the
 *  left, Outliner over Details on the right, Content and the log tabbed under the viewport. */
function addFixed(api: DockviewApi, id: FixedPanelId) {
  const def = FIXED_PANELS.find((p) => p.id === id);
  if (def === undefined) return;
  const near = (...choices: [string, "left" | "right" | "above" | "below" | "within"][]) => {
    for (const [ref, direction] of choices) {
      const panel = api.getPanel(ref);
      if (panel !== undefined) return { position: { referencePanel: panel, direction } };
    }
    return {};
  };
  const position =
    id === "viewport"
      ? near(["outliner", "left"], ["content", "above"])
      : id === "outliner"
        ? near(["details", "above"], ["viewport", "right"])
        : id === "details"
          ? near(["outliner", "below"], ["viewport", "right"])
          : id === "content"
            ? near(["log", "within"], ["viewport", "below"])
            : near(["content", "within"], ["viewport", "below"]);
  api.addPanel({
    id,
    component: id,
    title: def.title,
    // The viewport stays mounted while hidden, so a tab switch keeps its camera.
    ...(id === "viewport" ? { renderer: "always" as const } : {}),
    ...position,
  });
}

/** A new document panel (not a map) joins the other documents, else tabs with the viewport. */
function addDocument(api: DockviewApi, doc: number, file: string) {
  const sibling = api.panels.find((p) => docOfPanel(p.id) !== null) ?? api.getPanel("viewport");
  api.addPanel({
    id: docPanelId(doc),
    component: "document",
    title: baseName(file),
    params: { doc },
    ...(sibling === undefined ? {} : { position: { referencePanel: sibling, direction: "within" as const } }),
  });
}

function buildDefault(api: DockviewApi) {
  api.clear();
  for (const p of FIXED_PANELS) addFixed(api, p.id);
  api.getPanel("content")?.api.setActive();
  const right = api.getPanel("outliner")?.group;
  right?.api.setSize({ width: Math.round(Math.min(DEFAULT_SIZES.right, api.width * DEFAULT_SIZES.rightShare)) });
  api.getPanel("content")?.group.api.setSize({ height: Math.round(Math.min(DEFAULT_SIZES.bottom, api.height * DEFAULT_SIZES.bottomShare)) });
  // Outliner and Details share the right column half and half.
  const details = api.getPanel("details")?.group;
  if (right !== undefined && details !== undefined) details.api.setSize({ height: Math.round((right.height + details.height) / 2) });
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

  // Activating a document's panel shows that document (for the toolbar's Save); the level's
  // panels show the level.
  const { setShown, map } = wb;
  const chosenDoc = wb.documents.find((d) => d.file === wb.chosen)?.doc ?? null;
  useEffect(() => {
    if (api === null) return;
    const sub = api.onDidActivePanelChange(({ panel }) => {
      const doc =
        panel === undefined
          ? null
          : panel.id === "details" && chosenDoc !== null
            ? chosenDoc
            : LEVEL_PANELS.includes(panel.id)
              ? map
              : docOfPanel(panel.id);
      if (doc !== null) setShown(doc);
    });
    return () => sub.dispose();
  }, [api, setShown, map, chosenDoc]);

  // The panels follow the core's open documents; titles follow their files.
  const docs = `${wb.documents.map((d) => `${d.doc}=${d.file}`).join("|")}#${[...wb.tabless].join("|")}`;
  useEffect(() => {
    if (api === null) return;
    const sync = () => {
      const r = reconcile(
        api.panels.map((p) => p.id),
        wb.documents.filter((d) => !isMap(d.file) && !wb.tabless.has(d.file)).map((d) => d.doc),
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
    // `docs` stands for wb.documents' ids and files and the tabless files: the panels change
    // only when those do.
  }, [api, docs]);

  // Bring the shown document's panel forward (after opening a file, say); for a map, the
  // viewport when a document hides it.
  useEffect(() => {
    if (api === null || wb.shown === null) return;
    const panel = api.getPanel(docPanelId(wb.shown));
    if (panel !== undefined && !panel.api.isActive) panel.api.setActive();
    const viewport = api.getPanel("viewport");
    if (panel === undefined && wb.shown === wb.map && viewport !== undefined && !viewport.api.isVisible) viewport.api.setActive();
  }, [api, wb.shown, wb.map, docs]);

  return <DockviewReact className="dock" theme={theme} components={COMPONENTS} defaultTabComponent={DockTab} onReady={onReady} />;
}
