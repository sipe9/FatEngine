// The viewport: a transparent hole the host fills with the runtime renderer's picture of the
// map shown last (see viewports.ts). Until there is a picture, a line in the hole says why.
//
// Over the picture: the transform gizmo's toolbar at the top left (its tool, axes, action
// centre and snapping), the view's at the top right (stats on or off, render every frame, the
// 3D lines shown: grid, selection bounds, lights; the view mode: the lit picture or one of the
// renderer's debug views) and the stats at the bottom right
// (the selection's or the map's triangles and instances, the size, the GPU's time, the frame
// rate). The toolbar and its menu are marked `data-fe-overlay` so the host gives the mouse to
// the page there; the stats let the mouse through to the viewport. The choices are kept
// between sessions (`localStorage`, `fe:viewport`). The viewport's keys (Q W E R, X) change
// the gizmo in the core, which tells the page (`viewport_gizmo`).
//
// G in the viewport (the core passes it on as `fe-viewport-key`) toggles game view: the
// picture without the editor's lines, gizmo and outlines, and without the gizmo bar. F11, in
// the viewport or anywhere on the page, toggles fullscreen: the viewport fills the window,
// the rest of the page hidden, and the window fills its monitor.

import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { ViewportStats } from "../../../schema/ipc";
import { useClient } from "../editor.ts";
import type { Json } from "../inspector/controls.ts";
import { assetLabel, type Glyph, Icon, type MenuEntry, MenuButton } from "../kit/index.ts";
import { entitiesOf } from "../outliner/outline.ts";
import { baseName } from "../text.ts";
import { DEFAULT_VIEW, registerViewport, unregisterViewport, type ViewOptions } from "../viewports.ts";
import { useWorkbench } from "../workbench.ts";
import {
  ACTION_CENTERS,
  GIZMO_SPACES,
  GIZMO_TOOLS,
  type Gizmo,
  gizmoOptions,
  SHOW_LINES,
  SNAP_STEPS,
  type Snap,
  showOptions,
  snapLabel,
  statsLines,
  VIEW_MODES,
  viewMode,
} from "./viewportView.ts";

/** The snapping kinds: their toolbar glyph and what their toggle says. */
const SNAP_KINDS = [
  { kind: "move", glyph: "grid", label: "Snap moves to the grid" },
  { kind: "rotate", glyph: "angle", label: "Snap turns" },
  { kind: "scale", glyph: "scale", label: "Snap scale" },
] as const;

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
      gizmo: gizmoOptions(saved?.gizmo),
      show: showOptions(saved?.show),
      game_view: false,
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
  const [full, setFull] = useState(false);

  useEffect(() => {
    const element = hole.current;
    if (element === null) return;
    registerViewport(MAIN_VIEWPORT, element, map, view);
    return () => unregisterViewport(MAIN_VIEWPORT);
    // `full` moves the element (into the body and back).
  }, [map, view, full]);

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
  useEffect(
    () =>
      client.onViewportGizmo((id, g) => {
        if (id === MAIN_VIEWPORT) setView((v) => ({ ...v, gizmo: gizmoOptions(g) }));
      }),
    [client],
  );

  // G and F11 from the viewport (the core passes them on), and F11 anywhere on the page.
  useEffect(() => {
    const onViewportKey = (e: Event) => {
      const { viewport, key } = (e as CustomEvent<{ viewport: string; key: string }>).detail;
      if (viewport !== MAIN_VIEWPORT) return;
      if (key === "g") setView((v) => ({ ...v, game_view: !v.game_view }));
      if (key === "F11") setFull((f) => !f);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "F11" || e.repeat) return;
      e.preventDefault();
      setFull((f) => !f);
    };
    window.addEventListener("fe-viewport-key", onViewportKey);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("fe-viewport-key", onViewportKey);
      window.removeEventListener("keydown", onKey);
    };
  }, []);

  // Fullscreen: the page hides all but this viewport and the window fills its monitor.
  useEffect(() => {
    if (!full) return;
    globalThis.document.body.classList.add("fe-viewport-full");
    client.setFullscreen(true).catch(() => {});
    return () => {
      globalThis.document.body.classList.remove("fe-viewport-full");
      client.setFullscreen(false).catch(() => {});
    };
  }, [full, client]);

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
    for (const f of wb.assets ?? []) if (f.guid) names.set(f.guid, assetLabel(f.name).label);
    const entities = entitiesOf(document.root as Json, (g) => names.get(g));
    const paths = new Set(wb.selection.filter((s) => s.doc === document.doc).map((s) => s.path));
    return entities.filter((e) => e.kind === "scene" && e.path !== undefined && paths.has(e.path)).map((e) => e.label);
  }, [document, wb.assets, wb.selection]);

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

  const showEntries: MenuEntry[] = SHOW_LINES.map((l) => ({
    kind: "check",
    id: l.id,
    label: l.label,
    checked: view.show[l.id],
    onToggle: (on) => setView((v) => ({ ...v, show: { ...v.show, [l.id]: on } })),
  }));

  const setGizmo = (change: Partial<Gizmo>) => setView((v) => ({ ...v, gizmo: { ...v.gizmo, ...change } }));
  const choices = <T extends string>(list: readonly { id: T; label: string }[], current: T, onPick: (id: T) => void): MenuEntry[] =>
    list.map((c) => ({ kind: "item", id: c.id, label: c.label, checked: c.id === current, onSelect: () => onPick(c.id) }));
  const spaceEntries = choices(GIZMO_SPACES, view.gizmo.space, (space) => setGizmo({ space }));
  const centerEntries: MenuEntry[] = [
    { kind: "heading", label: "Action centre" },
    ...choices(ACTION_CENTERS, view.gizmo.center, (center) => setGizmo({ center })),
  ];
  const setSnap = (change: Partial<Snap>) => setView((v) => ({ ...v, gizmo: { ...v.gizmo, snap: { ...v.gizmo.snap, ...change } } }));
  const spaceLabel = GIZMO_SPACES.find((c) => c.id === view.gizmo.space)?.label ?? "World";
  const centerLabel = ACTION_CENTERS.find((c) => c.id === view.gizmo.center)?.label ?? "Selection";

  const shown = view.stats && stats !== null && live ? statsLines(stats, selected, file === undefined ? "" : baseName(file).replace(/\.fmap$/i, ""), view.realtime) : null;

  const panel = (
    <div className={`viewport${live ? " live" : ""}${full ? " full" : ""}`} ref={hole} data-fe-id="viewport:main" data-fe-map={file === undefined ? undefined : baseName(file)} data-fe-renderer={r.state}>
      {message !== null && <p className="viewport-message">{message}</p>}
      {live && !view.game_view && (
        <div className="viewport-bar left" data-fe-overlay="" data-fe-id="viewport:gizmo-bar">
          <div className="viewport-tools" role="group" aria-label="Transform tool">
            {GIZMO_TOOLS.map((t) => (
              <ToggleButton
                key={t.id}
                glyph={t.id}
                label={`${t.label} (${t.key})`}
                on={view.gizmo.tool === t.id}
                id={`viewport:tool:${t.id}`}
                onToggle={() => setGizmo({ tool: t.id })}
              />
            ))}
          </div>
          <MenuButton label={spaceLabel} entries={spaceEntries} id="viewport:space" title="Axes (X toggles World and Local)" />
          <MenuButton label={centerLabel} entries={centerEntries} id="viewport:center" title="Action centre: where the gizmo stands and what rotation and scale turn about" />
          {SNAP_KINDS.map(({ kind, glyph, label }) => {
            const on = view.gizmo.snap[`${kind}_on`];
            const step = view.gizmo.snap[`${kind}_step`];
            const entries: MenuEntry[] = SNAP_STEPS[kind].map((value) => ({
              kind: "item",
              id: String(value),
              label: snapLabel(kind, value),
              checked: value === step,
              onSelect: () => setSnap({ [`${kind}_step`]: value, [`${kind}_on`]: true }),
            }));
            return (
              <div className="viewport-snap" key={kind}>
                <ToggleButton glyph={glyph} label={`${label} (Ctrl while dragging turns it the other way)`} on={on} id={`viewport:snap:${kind}`} onToggle={() => setSnap({ [`${kind}_on`]: !on })} />
                <MenuButton label={snapLabel(kind, step)} entries={entries} id={`viewport:snap:${kind}:step`} title={`${label}: the step`} />
              </div>
            );
          })}
        </div>
      )}
      {live && (
        <div className="viewport-bar" data-fe-overlay="" data-fe-id="viewport:bar">
          <ToggleButton
            glyph="game"
            label="Game view: the picture without the editor's lines, gizmo and outlines (G)"
            on={view.game_view}
            id="viewport:game-view"
            onToggle={() => setView((v) => ({ ...v, game_view: !v.game_view }))}
          />
          <ToggleButton glyph="fullscreen" label="Fullscreen (F11)" on={full} id="viewport:fullscreen" onToggle={() => setFull((f) => !f)} />
          <ToggleButton glyph="stats" label="Stats" on={view.stats} id="viewport:stats" onToggle={() => setView((v) => ({ ...v, stats: !v.stats }))} />
          <ToggleButton
            glyph="realtime"
            label="Render every frame"
            on={view.realtime}
            id="viewport:realtime"
            onToggle={() => setView((v) => ({ ...v, realtime: !v.realtime }))}
          />
          <MenuButton label="Show" entries={showEntries} id="viewport:show" title="3D lines over the picture" />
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
  // Fullscreen renders into the body: dockview's containers would hold a fixed element in.
  return full ? createPortal(panel, globalThis.document.body) : panel;
}

function ToggleButton({ glyph, label, on, id, onToggle }: { glyph: Glyph; label: string; on: boolean; id: string; onToggle: () => void }) {
  return (
    <button type="button" className={on ? "fe-button viewport-toggle on" : "fe-button viewport-toggle"} aria-pressed={on} aria-label={label} title={label} data-fe-id={id} onClick={onToggle}>
      <Icon glyph={glyph} size={14} />
    </button>
  );
}
