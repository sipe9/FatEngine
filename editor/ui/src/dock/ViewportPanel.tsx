// The viewport: a transparent hole the host fills with the runtime renderer's picture of the
// map shown last (see viewports.ts). Until there is a picture, a line in the hole says why.
//
// Over the picture: a toolbar at the top right (stats on or off, render every frame, the view
// mode: the lit picture or one of the renderer's debug views) and the stats at the bottom right
// (the selection's or the map's triangles and instances, the size, the GPU's time, the frame
// rate). The toolbar and its menu are marked `data-fe-overlay` so the host gives the mouse to
// the page there; the stats let the mouse through to the viewport. The choices are kept
// between sessions (`localStorage`, `fe:viewport`).

import { useEffect, useMemo, useRef, useState } from "react";
import type { ViewportStats } from "../../../schema/ipc";
import { useClient } from "../editor.ts";
import type { Json } from "../inspector/controls.ts";
import { assetLabel, Icon, type MenuEntry, MenuButton } from "../kit/index.ts";
import { entitiesOf } from "../outliner/outline.ts";
import { baseName } from "../text.ts";
import { DEFAULT_VIEW, registerViewport, unregisterViewport, type ViewOptions } from "../viewports.ts";
import { useWorkbench } from "../workbench.ts";
import { statsLines, VIEW_MODES, viewMode } from "./viewportView.ts";

/** The main viewport's id (the core keeps a viewport's camera and GPU state by id). */
export const MAIN_VIEWPORT = "main";

const STORE = "fe:viewport";

function loadView(): ViewOptions {
  try {
    const saved = JSON.parse(localStorage.getItem(STORE) ?? "null") as Partial<ViewOptions> | null;
    return {
      debug_view: typeof saved?.debug_view === "string" ? viewMode(saved.debug_view).id : "",
      realtime: saved?.realtime === true,
      stats: saved?.stats === true,
    };
  } catch {
    return DEFAULT_VIEW;
  }
}

export function ViewportPanel() {
  const wb = useWorkbench();
  const client = useClient();
  const hole = useRef<HTMLDivElement>(null);
  const map = wb.map;
  const [view, setView] = useState<ViewOptions>(loadView);
  const [stats, setStats] = useState<ViewportStats | null>(null);

  useEffect(() => {
    const element = hole.current;
    if (element === null) return;
    registerViewport(MAIN_VIEWPORT, element, map, view);
    return () => unregisterViewport(MAIN_VIEWPORT);
  }, [map, view]);

  useEffect(() => {
    try {
      localStorage.setItem(STORE, JSON.stringify(view));
    } catch {
      // Storage full or off: the choice lasts this session.
    }
  }, [view]);

  useEffect(
    () =>
      client.onViewportStats((id, s) => {
        if (id === MAIN_VIEWPORT) setStats(s);
      }),
    [client],
  );
  useEffect(() => {
    if (!view.stats) setStats(null);
  }, [view.stats]);

  const document = wb.documents.find((d) => d.doc === map);
  const file = document?.file;
  const r = wb.renderer;
  const message =
    file === undefined
      ? "Open a map to see it here"
      : r.state === "starting"
        ? "Starting the renderer..."
        : r.state === "unavailable"
          ? `No viewport: ${r.reason}`
          : null;
  const live = file !== undefined && r.state === "ready";

  // The selected placements' names, as the Outliner shows them.
  const selected = useMemo(() => {
    if (document === undefined) return [];
    const names = new Map<string, string>();
    for (const f of wb.files ?? []) if (f.guid) names.set(f.guid, assetLabel(f.name).label);
    const entities = entitiesOf(document.root as Json, (g) => names.get(g));
    const paths = new Set(wb.selection.filter((s) => s.doc === document.doc).map((s) => s.path));
    return entities.filter((e) => e.kind === "scene" && e.path !== undefined && paths.has(e.path)).map((e) => e.label);
  }, [document, wb.files, wb.selection]);

  const mode = viewMode(view.debug_view);
  const modeEntries: MenuEntry[] = VIEW_MODES.flatMap((group, i): MenuEntry[] => [
    ...(i === 0 ? [] : [{ kind: "separator" } as const]),
    { kind: "heading", label: group.heading },
    ...group.modes.map(
      (m): MenuEntry => ({
        kind: "item",
        id: m.id === "" ? "lit" : m.id,
        label: m.label,
        checked: m.id === mode.id,
        onSelect: () => setView((v) => ({ ...v, debug_view: m.id })),
      }),
    ),
  ]);

  const shown = view.stats && stats !== null && live ? statsLines(stats, selected, file === undefined ? "" : baseName(file).replace(/\.fmap$/i, ""), view.realtime) : null;

  return (
    <div className={live ? "viewport live" : "viewport"} ref={hole} data-fe-id="viewport:main" data-fe-map={file === undefined ? undefined : baseName(file)} data-fe-renderer={r.state}>
      {message !== null && <p className="viewport-message">{message}</p>}
      {live && (
        <div className="viewport-bar" data-fe-overlay="" data-fe-id="viewport:bar">
          <ToggleButton glyph="stats" label="Stats" on={view.stats} id="viewport:stats" onToggle={() => setView((v) => ({ ...v, stats: !v.stats }))} />
          <ToggleButton
            glyph="realtime"
            label="Render every frame"
            on={view.realtime}
            id="viewport:realtime"
            onToggle={() => setView((v) => ({ ...v, realtime: !v.realtime }))}
          />
          <MenuButton label={mode.label} entries={modeEntries} id="viewport:mode" title="View mode" />
        </div>
      )}
      {shown !== null && (
        <div className="viewport-stats" data-fe-id="viewport:stats-text" aria-live="off">
          <div className="viewport-stats-title">{shown.title}</div>
          {shown.lines.map((line) => (
            <div key={line}>{line}</div>
          ))}
        </div>
      )}
    </div>
  );
}

function ToggleButton({ glyph, label, on, id, onToggle }: { glyph: "stats" | "realtime"; label: string; on: boolean; id: string; onToggle: () => void }) {
  return (
    <button type="button" className={on ? "fe-button viewport-toggle on" : "fe-button viewport-toggle"} aria-pressed={on} aria-label={label} title={label} data-fe-id={id} onClick={onToggle}>
      <Icon glyph={glyph} size={14} />
    </button>
  );
}
