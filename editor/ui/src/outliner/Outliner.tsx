// The Outliner: every open map as a tree (outline.ts), the level's in bold. Clicking a
// placement or a light selects it in the document (Ctrl adds, Shift runs), the selection the
// inspector and the viewports share; clicking another row chooses what Details shows. A map's
// row carries its unsaved mark and a close button.

import "./outliner.css";

import { useMemo, useState } from "react";
import type { DocumentState } from "../../../schema/ipc";
import { isMap } from "../dock/layout.ts";
import { useClient } from "../editor.ts";
import { modeOf, nextSelection } from "../inspector/multi.ts";
import { assetLabel } from "../kit/assets.ts";
import { baseName } from "../text.ts";
import { useWorkbench } from "../workbench.ts";
import { type OutlineKind, type OutlineNode, outlineOf, visibleRows } from "./outline.ts";

export function OutlinerPanel() {
  const wb = useWorkbench();
  const maps = wb.documents.filter((d) => isMap(d.file));
  // Asset names by GUID, for placed scenes.
  const names = useMemo(() => {
    const byGuid = new Map<string, string>();
    for (const f of wb.files ?? []) if (f.guid) byGuid.set(f.guid, assetLabel(f.name).label);
    return byGuid;
  }, [wb.files]);
  // Rows toggled from how they start, `doc:key`: every row starts open except the roots of
  // maps other than the level.
  const [toggled, setToggled] = useState<ReadonlySet<string>>(new Set());
  const toggle = (id: string) =>
    setToggled((old) => {
      const next = new Set(old);
      if (!next.delete(id)) next.add(id);
      return next;
    });

  return (
    <div className="dock-panel">
      <div className="outliner" role="tree" aria-label="Outliner" data-fe-id="outliner">
        {maps.length === 0 && <p className="outliner-empty">Open a map from Content to see what it holds.</p>}
        {maps.map((d) => (
          <MapTree key={d.doc} document={d} names={names} toggled={toggled} onToggle={toggle} />
        ))}
      </div>
    </div>
  );
}

function MapTree({
  document,
  names,
  toggled,
  onToggle,
}: {
  document: DocumentState;
  names: ReadonlyMap<string, string>;
  toggled: ReadonlySet<string>;
  onToggle: (id: string) => void;
}) {
  const wb = useWorkbench();
  const client = useClient();
  const doc = document.doc;
  // Rows are named by the map's file name in `data-fe-id`s (scripts know files, not ids).
  const tag = baseName(document.file);
  const tree = outlineOf(document.root as never, baseName(document.file), (g) => names.get(g));
  const mine = new Set([...toggled].filter((k) => k.startsWith(`${doc}:`)).map((k) => k.slice(`${doc}:`.length)));
  // Collapsed rows: the toggled ones, with the root's start flipped for maps other than the level.
  if (wb.map !== doc && !mine.delete("map")) mine.add("map");
  const order = wb.selection.filter((s) => s.doc === doc).map((s) => s.path);
  const selected = new Set(order);
  // The row standing for what Details shows of the level: a part of it, or the map's own row
  // for the whole map (nothing chosen, or a selection that has emptied).
  const f = wb.focus?.doc === doc ? wb.focus : null;
  const shownKey =
    wb.map !== doc ? null : f === null || (f.show === "selection" && order.length === 0) ? "map" : f.show === "selection" ? null : f.key;
  const conflict = wb.disk.some((c) => c.doc === doc);

  const choose = (node: OutlineNode, e: React.MouseEvent) => {
    wb.showMap(doc);
    wb.setShown(doc);
    if (node.path !== undefined) {
      const items = nextSelection(order, node.path, modeOf(e)).map((path) => ({ doc, path }));
      void wb.attempt(() => client.execute("selection.set", { items }));
      wb.setFocus({ doc, key: node.path, show: "selection" });
    } else if (node.focus !== undefined) {
      if (order.length > 0) void wb.attempt(() => client.execute("selection.clear", {}));
      wb.setFocus({ doc, key: node.key, show: node.focus });
    }
  };

  return (
    <>
      {visibleRows(tree, mine).map(({ node, depth }) => {
        const id = `${doc}:${node.key}`;
        const isRoot = node.kind === "map";
        const on = (node.path !== undefined && selected.has(node.path)) || node.key === shownKey;
        const open = node.children !== undefined && !mine.has(node.key);
        return (
          <div
            key={node.key}
            role="treeitem"
            aria-selected={on}
            aria-expanded={node.children === undefined ? undefined : open}
            className={["outliner-row", on ? "selected" : "", isRoot ? (wb.map === doc ? "level" : "other-map") : ""].join(" ")}
            style={{ paddingLeft: 4 + depth * 14 }}
            data-fe-id={`outliner:${tag}:${node.key}`}
            data-fe-dirty={isRoot ? document.dirty : undefined}
            title={isRoot ? (wb.map === doc ? `${document.file}
The level: the Viewport and Details show it` : `${document.file}
Open; click to make it the level`) : undefined}
            onClick={(e) => (node.kind === "folder" ? onToggle(id) : choose(node, e))}
          >
            {node.children !== undefined ? (
              <button
                type="button"
                className="outliner-twist"
                aria-label={open ? "Collapse" : "Expand"}
                data-fe-id={`outliner:${tag}:${node.key}:toggle`}
                onClick={(e) => {
                  e.stopPropagation();
                  onToggle(id);
                }}
              >
                <svg viewBox="0 0 16 16" width="10" height="10" aria-hidden="true">
                  <path d={open ? "M3 5.5l5 5 5-5" : "M5.5 3l5 5-5 5"} fill="none" stroke="currentColor" strokeWidth="1.6" />
                </svg>
              </button>
            ) : (
              <span className="outliner-twist" />
            )}
            <KindIcon kind={node.kind} />
            <span className="outliner-label">{node.label}</span>
            {node.note !== undefined && <span className="outliner-note">{node.note}</span>}
            {isRoot && conflict && (
              <span className="outliner-note warn" data-fe-id={`outliner:${tag}:disk`}>
                changed on disk
              </span>
            )}
            {isRoot && document.dirty && <span className="dirty-mark" title="Unsaved changes" />}
            {isRoot && (
              <button
                type="button"
                className="dock-tab-close outliner-close"
                aria-label={`Close ${node.note ?? node.label}`}
                title={document.dirty ? "Close, discarding unsaved changes" : "Close"}
                data-fe-id={`outliner:${tag}:close`}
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
      })}
    </>
  );
}

/** A small line icon per kind of row (16 px grid, stroked in the row's colour). */
const ICONS: Record<OutlineKind, string> = {
  map: "M2.5 4l3.5-1.5 4 1.5 3.5-1.5v9.5l-3.5 1.5-4-1.5-3.5 1.5zM6 2.5v9.5M10 4v9.5",
  folder: "M2.5 4.5h4l1.5 1.5h5.5v6.5h-11z",
  sun: "M8 5.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 1 0 0-5M8 1.5v2M8 12.5v2M1.5 8h2M12.5 8h2M3.4 3.4l1.4 1.4M11.2 11.2l1.4 1.4M3.4 12.6l1.4-1.4M11.2 4.8l1.4-1.4",
  sky: "M4.5 12h7a2.5 2.5 0 0 0 0-5 3.5 3.5 0 0 0-6.8-.8A2.9 2.9 0 0 0 4.5 12z",
  exposure: "M8 2.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 1 0 0-11M8 2.5v11M4.5 6.5h2M5.5 5.5v2M9.5 9.5h2",
  gi: "M2.5 3.5l5.5 9 5.5-9M5.5 13.5h5",
  "instance-field": "M3 3h3v3H3zM10 3h3v3h-3zM3 10h3v3H3zM10 10h3v3h-3z",
  scene: "M8 2.5l5 2.75v5.5L8 13.5l-5-2.75v-5.5zM3 5.25L8 8l5-2.75M8 8v5.5",
  "point-light": "M8 3a3.5 3.5 0 0 0-2 6.4V11h4V9.4A3.5 3.5 0 0 0 8 3zM6.5 13h3",
  "spot-light": "M6 2.5h4l3 8H3zM5 13.5l-1 1M8 13.5v1.5M11 13.5l1 1",
  "light-field": "M4 4.5a1.5 1.5 0 1 0 0 .01M12 4.5a1.5 1.5 0 1 0 0 .01M8 11.5a1.5 1.5 0 1 0 0 .01",
};

function KindIcon({ kind }: { kind: OutlineKind }) {
  return (
    <svg className={`outliner-icon kind-${kind}`} viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
      <path d={ICONS[kind]} fill="none" stroke="currentColor" strokeWidth="1.2" strokeLinejoin="round" strokeLinecap="round" />
    </svg>
  );
}
