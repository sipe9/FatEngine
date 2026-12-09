// The Outliner: every open map as a tree (outline.ts), the level's in bold, other maps dimmed.
// - A toolbar: Add (a placed scene, a point or spot light, a folder; into the level), a search
//   box and Filter (which groups show).
// - Columns: show (the eye: hidden entities are not drawn in the viewports) and lock (locked
//   ones are not picked there), for entities and the map's own folders (all inside).
// - Clicking a placement or a light selects it in the document (Ctrl adds, Shift runs), the
//   selection the inspector and the viewports share; clicking another row chooses what Details
//   shows; a folder's row opens and closes it.
// - Rows are dragged onto a folder (or the map's row, the top level) to move them there; a
//   double-click or F2 renames; right-click has the rest (rename, duplicate, delete, move,
//   folders). Edits go through `doc.apply`, one undo step each (edits.ts).

import "./outliner.css";

import { type ReactNode, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { DocumentState } from "../../../schema/ipc";
import { isMap } from "../dock/layout.ts";
import { useClient } from "../editor.ts";
import type { Json } from "../inspector/controls.ts";
import { modeOf, nextSelection } from "../inspector/multi.ts";
import { assetLabel } from "../kit/assets.ts";
import { type MenuEntry, MenuButton, useContextMenu } from "../kit/index.ts";
import { baseName } from "../text.ts";
import { useWorkbench } from "../workbench.ts";
import { applyOps, copied, copySelected, cutSelected, deleteSelected, duplicateSelected, onClipboard, pasteInto, selectedEntities } from "./commands.ts";
import { addFolder, addLight, addPlacement, deleteFolder, moveToFolder, type Op, rename, renameFolder, setHidden, setLocked } from "./edits.ts";
import {
  CATEGORIES,
  type Category,
  entitiesIn,
  folderName,
  foldersOf,
  freshFolder,
  type OutlineKind,
  type OutlineNode,
  outlineOf,
  parentFolder,
  visibleRows,
} from "./outline.ts";

const FILTER_KEY = "fe:outliner-filter";

function loadFilter(): Set<Category> {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(FILTER_KEY) ?? "[]");
    return new Set(Array.isArray(saved) ? saved.filter((c): c is Category => CATEGORIES.some((k) => k.id === c)) : []);
  } catch {
    return new Set();
  }
}

type Scenes = { guid: string; name: string }[];
type Run = (doc: number, ops: Op[], select?: string) => void;

/** The scene assets a placement can place, by GUID and name. */
function useScenes(): Scenes {
  const wb = useWorkbench();
  return useMemo(
    () =>
      (wb.assets ?? [])
        .filter((f) => f.format === "fe.scene" && typeof f.guid === "string")
        .map((f) => ({ guid: f.guid as string, name: assetLabel(f.name).label })),
    [wb.assets],
  );
}

/** What the Outliner's Add (and a folder's or the map's context menu) offers for map `doc`,
 *  added into `folder`. `onFolder`: a new folder was added (to rename it). */
function addEntries(doc: DocumentState | undefined, folder: string, scenes: Scenes, run: Run, onFolder: (doc: number, path: string) => void): MenuEntry[] {
  const disabled = doc === undefined;
  const root = (doc?.root ?? null) as Json;
  const id = doc?.doc ?? -1;
  return [
    {
      kind: "submenu",
      id: "scene",
      label: "Placed scene",
      disabled: disabled || scenes.length === 0,
      entries: scenes.map((s) => ({
        kind: "item",
        id: s.name,
        label: s.name,
        onSelect: () => {
          const { ops, added } = addPlacement(root, s.guid, folder);
          run(id, ops, added);
        },
      })),
    },
    { kind: "heading", label: "Lights" },
    {
      kind: "item",
      id: "point-light",
      label: "Point light",
      disabled,
      onSelect: () => {
        const { ops, added } = addLight(root, false, folder);
        run(id, ops, added);
      },
    },
    {
      kind: "item",
      id: "spot-light",
      label: "Spot light",
      disabled,
      onSelect: () => {
        const { ops, added } = addLight(root, true, folder);
        run(id, ops, added);
      },
    },
    { kind: "separator" },
    {
      kind: "item",
      id: "folder",
      label: "Folder",
      disabled,
      onSelect: () => {
        const path = freshFolder(foldersOf(root), folder);
        run(id, addFolder(root, path));
        onFolder(id, path);
      },
    },
  ];
}

export function OutlinerPanel() {
  const wb = useWorkbench();
  const client = useClient();
  const maps = wb.documents.filter((d) => isMap(d.file));
  const level = maps.find((d) => d.doc === wb.map);
  const scenes = useScenes();
  // Asset names by GUID, for placed scenes.
  const names = useMemo(() => {
    const byGuid = new Map<string, string>();
    for (const f of wb.assets ?? []) if (f.guid) byGuid.set(f.guid, assetLabel(f.name).label);
    return byGuid;
  }, [wb.assets]);
  const [search, setSearch] = useState("");
  const [filtered, setFiltered] = useState<ReadonlySet<Category>>(loadFilter);
  useEffect(() => {
    try {
      localStorage.setItem(FILTER_KEY, JSON.stringify([...filtered]));
    } catch {
      // A full or disabled storage only forgets the filter.
    }
  }, [filtered]);
  // Rows toggled from how they start, `doc:key`: every row starts open except the roots of
  // maps other than the level.
  const [toggled, setToggled] = useState<ReadonlySet<string>>(new Set());
  const toggle = (id: string) =>
    setToggled((old) => {
      const next = new Set(old);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  // The row being renamed, `doc:key`.
  const [renaming, setRenaming] = useState<string | null>(null);

  const run: Run = (doc, ops, select) => {
    void applyOps(client, wb.attempt, doc, ops).then((done) => {
      if (done && select !== undefined) {
        void wb.attempt(() => client.execute("selection.set", { items: [{ doc, path: select }] }));
        wb.setFocus({ doc, key: select, show: "selection" });
      }
    });
  };

  const filterEntries: MenuEntry[] = CATEGORIES.map((c) => ({
    kind: "check",
    id: c.id,
    label: c.label,
    checked: !filtered.has(c.id),
    onToggle: (on) =>
      setFiltered((old) => {
        const next = new Set(old);
        if (on) next.delete(c.id);
        else next.add(c.id);
        return next;
      }),
  }));

  return (
    <div className="dock-panel">
      <div className="outliner-bar">
        <MenuButton
          id="outliner:add"
          label={
            <>
              <PlusIcon /> Add
            </>
          }
          title={level === undefined ? "Open a map first" : `Add to ${baseName(level.file)}`}
          entries={addEntries(level, "", scenes, run, (doc, path) => setRenaming(`${doc}:folder:${path}`))}
        />
        <input
          className="fe-text outliner-search"
          type="search"
          placeholder="Search"
          value={search}
          spellCheck={false}
          data-fe-id="outliner:search"
          onChange={(e) => setSearch(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") setSearch("");
          }}
        />
        <MenuButton id="outliner:filter" label={filtered.size === 0 ? "Filter" : `Filter (${CATEGORIES.length - filtered.size})`} entries={filterEntries} />
      </div>
      <div className="outliner-header" aria-hidden="true">
        <span className="outliner-col" title="Shown in the viewports">
          <EyeIcon open />
        </span>
        <span className="outliner-col" title="Locked: not picked in the viewports">
          <LockIcon locked />
        </span>
        <span className="outliner-name-head">Name</span>
      </div>
      <div className="outliner" role="tree" aria-label="Outliner" data-fe-id="outliner">
        {maps.length === 0 && <p className="outliner-empty">Open a map from Content to see what it holds.</p>}
        {maps.map((d) => (
          <MapTree
            key={d.doc}
            document={d}
            names={names}
            scenes={scenes}
            search={search}
            filtered={filtered}
            toggled={toggled}
            onToggle={toggle}
            renaming={renaming}
            setRenaming={setRenaming}
            run={run}
          />
        ))}
      </div>
    </div>
  );
}

interface TreeProps {
  document: DocumentState;
  names: ReadonlyMap<string, string>;
  scenes: Scenes;
  search: string;
  filtered: ReadonlySet<Category>;
  toggled: ReadonlySet<string>;
  onToggle: (id: string) => void;
  renaming: string | null;
  setRenaming: (id: string | null) => void;
  run: Run;
}

/** A drag of rows: what moves (entities by pointer, or one folder) and where it would go. */
interface Drag {
  x: number;
  y: number;
  moving: boolean;
  entities: string[];
  folder?: string;
  target?: string;
}

function MapTree({ document, names, scenes, search, filtered, toggled, onToggle, renaming, setRenaming, run }: TreeProps) {
  const wb = useWorkbench();
  const client = useClient();
  const doc = document.doc;
  const root = document.root as Json;
  // Rows are named by the map's file name in `data-fe-id`s (scripts know files, not ids).
  const tag = baseName(document.file);
  const tree = outlineOf(root, baseName(document.file), (g) => names.get(g), { hidden: filtered, search });
  const mine = new Set([...toggled].filter((k) => k.startsWith(`${doc}:`)).map((k) => k.slice(`${doc}:`.length)));
  // Collapsed rows: the toggled ones, with the root's start flipped for maps other than the level.
  if (wb.map !== doc && !mine.delete("map")) mine.add("map");
  // Searching opens every folder.
  const collapsed = search.trim() === "" ? mine : new Set<string>();
  const order = wb.selection.filter((s) => s.doc === doc).map((s) => s.path);
  const selected = new Set(order);
  // The row standing for what Details shows of the level: a part of it, or the map's own row
  // for the whole map (nothing chosen, or a selection that has emptied).
  const f = wb.focus?.doc === doc ? wb.focus : null;
  const shownKey =
    wb.map !== doc ? null : f === null || (f.show === "selection" && order.length === 0) ? "map" : f.show === "selection" ? null : f.key;
  const conflict = wb.disk.some((c) => c.doc === doc);
  const menu = useContextMenu(`outliner:${tag}:menu`);
  const drag = useRef<Drag | null>(null);
  const [dropOn, setDropOn] = useState<string | null>(null);
  const clipboard = useSyncExternalStore(onClipboard, copied);
  const justDragged = useRef(false);
  const newFolder = (d: number, p: string) => setRenaming(`${d}:folder:${p}`);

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

  /** The entities a row's action applies to: the selection when the row is in it. */
  const targets = (node: OutlineNode): string[] => {
    if (node.path !== undefined && selected.has(node.path)) return selectedEntities(wb.selection, doc);
    return entitiesIn(node);
  };

  const commitRename = (node: OutlineNode, value: string) => {
    setRenaming(null);
    const text = value.trim();
    if (node.path !== undefined) {
      if (text !== node.label) run(doc, rename(root, node.path, text));
    } else if (node.folder !== undefined && text !== "" && !text.includes("/") && text !== node.label) {
      const parent = parentFolder(node.folder);
      run(doc, renameFolder(root, node.folder, parent === "" ? text : `${parent}/${text}`));
    }
  };

  const flags = (paths: string[], hidden: boolean | "mixed" | undefined, locked: boolean | "mixed" | undefined): MenuEntry[] => [
    {
      kind: "item",
      id: "visibility",
      label: hidden === true ? "Show" : "Hide",
      disabled: paths.length === 0,
      onSelect: () => run(doc, setHidden(root, paths, hidden !== true)),
    },
    {
      kind: "item",
      id: "lock",
      label: locked === true ? "Unlock" : "Lock",
      disabled: paths.length === 0,
      onSelect: () => run(doc, setLocked(root, paths, locked !== true)),
    },
  ];

  const contextEntries = (node: OutlineNode): MenuEntry[] => {
    const folders = foldersOf(root);
    const key = `${doc}:${node.key}`;
    if (node.kind === "map") {
      return [
        { kind: "submenu", id: "add", label: "Add", entries: addEntries(document, "", scenes, run, newFolder) },
        { kind: "item", id: "paste", label: "Paste", shortcut: "Ctrl+V", disabled: clipboard === null, onSelect: () => void pasteInto(client, wb.attempt, doc, root) },
        { kind: "separator" },
        { kind: "item", id: "level", label: "Make it the level", disabled: wb.map === doc, onSelect: () => wb.showMap(doc) },
        { kind: "item", id: "close", label: "Close map", onSelect: () => wb.close(doc) },
      ];
    }
    if (node.kind === "folder" && node.folder !== undefined) {
      const folder = node.folder;
      return [
        { kind: "submenu", id: "add", label: "Add here", entries: addEntries(document, folder, scenes, run, newFolder) },
        { kind: "item", id: "rename", label: "Rename", shortcut: "F2", onSelect: () => setRenaming(key) },
        { kind: "separator" },
        ...flags(entitiesIn(node), node.hidden, node.locked),
        { kind: "separator" },
        { kind: "item", id: "delete", label: "Delete folder", danger: true, onSelect: () => run(doc, deleteFolder(root, folder)) },
      ];
    }
    if (node.path === undefined) return [];
    const paths = targets(node);
    const items = paths.map((path) => ({ doc, path }));
    const here = node.folder ?? "";
    return [
      { kind: "item", id: "rename", label: "Rename", shortcut: "F2", disabled: paths.length !== 1, onSelect: () => setRenaming(key) },
      { kind: "item", id: "cut", label: "Cut", shortcut: "Ctrl+X", onSelect: () => void cutSelected(client, wb.attempt, doc, root, items) },
      { kind: "item", id: "copy", label: "Copy", shortcut: "Ctrl+C", onSelect: () => copySelected(doc, root, items) },
      { kind: "item", id: "paste", label: "Paste", shortcut: "Ctrl+V", disabled: clipboard === null, onSelect: () => void pasteInto(client, wb.attempt, doc, root) },
      { kind: "item", id: "duplicate", label: "Duplicate", shortcut: "Ctrl+D", onSelect: () => void duplicateSelected(client, wb.attempt, doc, root, items) },
      { kind: "item", id: "delete", label: "Delete", shortcut: "Delete", danger: true, onSelect: () => void deleteSelected(client, wb.attempt, doc, items) },
      { kind: "separator" },
      {
        kind: "submenu",
        id: "move",
        label: "Move to",
        entries: [
          { kind: "item", id: "top", label: "The top level", disabled: here === "", onSelect: () => run(doc, moveToFolder(root, paths, "")) },
          ...folders.map(
            (f): MenuEntry => ({ kind: "item", id: f, label: f, disabled: f === here, onSelect: () => run(doc, moveToFolder(root, paths, f)) }),
          ),
          { kind: "separator" },
          {
            kind: "item",
            id: "new",
            label: "New folder",
            onSelect: () => {
              const path = freshFolder(folders, here);
              run(doc, [...addFolder(root, path), ...moveToFolder(root, paths, path)]);
              newFolder(doc, path);
            },
          },
        ],
      },
      { kind: "separator" },
      ...flags(paths, node.hidden, node.locked),
    ];
  };

  // Dragging rows onto folders: pointer events (WebView2's composition hosting has no OS drag
  // and drop without the host's help).
  const onPointerDown = (node: OutlineNode, e: React.PointerEvent) => {
    if (e.button !== 0 || (node.path === undefined && node.kind !== "folder")) return;
    if ((e.target as Element).closest("button, input") !== null) return;
    drag.current = {
      x: e.clientX,
      y: e.clientY,
      moving: false,
      entities: node.path !== undefined ? targets(node) : [],
      ...(node.kind === "folder" && node.folder !== undefined ? { folder: node.folder } : {}),
    };
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  const onPointerMove = (e: React.PointerEvent) => {
    const d = drag.current;
    if (d === null) return;
    if (!d.moving && Math.hypot(e.clientX - d.x, e.clientY - d.y) < 5) return;
    d.moving = true;
    const over = globalThis.document.elementFromPoint(e.clientX, e.clientY)?.closest<HTMLElement>(`[data-drop-doc="${doc}"]`);
    const target = over?.dataset.drop;
    const ok = target !== undefined && (d.folder === undefined || (target !== d.folder && !target.startsWith(`${d.folder}/`)));
    d.target = ok ? target : undefined;
    setDropOn(ok ? (target ?? null) : null);
  };
  const onPointerUp = () => {
    const d = drag.current;
    drag.current = null;
    setDropOn(null);
    if (d === null || !d.moving) return;
    // The release's click (if one follows) is not a click on the row.
    justDragged.current = true;
    setTimeout(() => {
      justDragged.current = false;
    }, 0);
    if (d.target === undefined) return;
    if (d.folder !== undefined) {
      const name = folderName(d.folder);
      run(doc, renameFolder(root, d.folder, d.target === "" ? name : `${d.target}/${name}`));
    } else {
      run(doc, moveToFolder(root, d.entities, d.target));
    }
  };

  return (
    <>
      {visibleRows(tree, collapsed).map(({ node, depth }) => {
        const id = `${doc}:${node.key}`;
        const isRoot = node.kind === "map";
        const on = (node.path !== undefined && selected.has(node.path)) || node.key === shownKey;
        const open = node.children !== undefined && !collapsed.has(node.key);
        const entityLike = node.path !== undefined || (node.kind === "folder" && node.folder !== undefined);
        const drop = isRoot ? "" : node.kind === "folder" ? node.folder : undefined;
        const inside = entityLike ? entitiesIn(node) : [];
        const editing = renaming === id;
        return (
          <div
            key={node.key}
            role="treeitem"
            aria-selected={on}
            aria-expanded={node.children === undefined ? undefined : open}
            className={[
              "outliner-row",
              on ? "selected" : "",
              isRoot ? (wb.map === doc ? "level" : "other-map") : "",
              node.hidden === true ? "hidden-entity" : "",
              drop !== undefined && dropOn === drop ? "drop" : "",
            ].join(" ")}
            data-fe-id={`outliner:${tag}:${node.key}`}
            data-fe-dirty={isRoot ? document.dirty : undefined}
            data-drop={drop}
            data-drop-doc={drop === undefined ? undefined : doc}
            title={
              isRoot
                ? wb.map === doc
                  ? `${document.file}\nThe level: the Viewport and Details show it`
                  : `${document.file}\nOpen; click to make it the level`
                : undefined
            }
            tabIndex={-1}
            onPointerDown={(e) => onPointerDown(node, e)}
            onPointerMove={onPointerMove}
            onPointerUp={onPointerUp}
            onPointerCancel={() => {
              drag.current = null;
              setDropOn(null);
            }}
            onClick={(e) => {
              if (justDragged.current) {
                justDragged.current = false;
                return;
              }
              if (editing) return;
              if (node.kind === "folder" || node.kind === "system") onToggle(id);
              else choose(node, e);
            }}
            onDoubleClick={() => {
              if (entityLike) setRenaming(id);
            }}
            onKeyDown={(e) => {
              if (e.key === "F2" && entityLike) {
                e.preventDefault();
                setRenaming(id);
              }
            }}
            onContextMenu={(e) => {
              if (node.path !== undefined && !selected.has(node.path)) choose(node, e);
              menu.open(e, contextEntries(node));
            }}
          >
            <span className="outliner-col">
              {entityLike && (
                <ToggleButton
                  on={node.hidden !== true}
                  mixed={node.hidden === "mixed"}
                  label={node.hidden === true ? "Show" : "Hide"}
                  id={`outliner:${tag}:${node.key}:visibility`}
                  disabled={inside.length === 0}
                  onClick={() => run(doc, setHidden(root, inside, node.hidden !== true))}
                >
                  <EyeIcon open={node.hidden !== true} />
                </ToggleButton>
              )}
            </span>
            <span className="outliner-col">
              {entityLike && (
                <ToggleButton
                  on={node.locked === true}
                  mixed={node.locked === "mixed"}
                  quiet
                  label={node.locked === true ? "Unlock" : "Lock"}
                  id={`outliner:${tag}:${node.key}:lock`}
                  disabled={inside.length === 0}
                  onClick={() => run(doc, setLocked(root, inside, node.locked !== true))}
                >
                  <LockIcon locked={node.locked === true} />
                </ToggleButton>
              )}
            </span>
            <span className="outliner-indent" style={{ width: depth * 14 }} />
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
            {editing ? (
              <RenameField
                initial={node.label}
                id={`outliner:${tag}:${node.key}:rename`}
                onDone={(v) => (v === null ? setRenaming(null) : commitRename(node, v))}
              />
            ) : (
              <span className="outliner-label">{node.label}</span>
            )}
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
                title={document.dirty ? "Close, asking about unsaved changes" : "Close"}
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
      {menu.menu}
    </>
  );
}

/** A name typed in place: Enter or leaving the field keeps it, Escape gives up (`null`). */
function RenameField({ initial, id, onDone }: { initial: string; id: string; onDone: (value: string | null) => void }) {
  const ref = useRef<HTMLInputElement>(null);
  const done = useRef(false);
  useEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  const finish = (value: string | null) => {
    if (done.current) return;
    done.current = true;
    onDone(value);
  };
  return (
    <input
      ref={ref}
      className="fe-text outliner-rename"
      defaultValue={initial}
      spellCheck={false}
      data-fe-id={id}
      onClick={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
      onPointerDown={(e) => e.stopPropagation()}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === "Enter") finish(e.currentTarget.value);
        else if (e.key === "Escape") finish(null);
      }}
      onBlur={(e) => finish(e.currentTarget.value)}
    />
  );
}

function ToggleButton(props: {
  on: boolean;
  mixed: boolean;
  quiet?: boolean;
  label: string;
  id: string;
  disabled: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  const { on, mixed, quiet, label, id, disabled, onClick, children } = props;
  return (
    <button
      type="button"
      className={["outliner-toggle", on ? "on" : "off", mixed ? "mixed" : "", quiet ? "quiet" : ""].join(" ")}
      aria-label={label}
      aria-pressed={on}
      title={label}
      disabled={disabled}
      data-fe-id={id}
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      {children}
    </button>
  );
}

function EyeIcon({ open }: { open: boolean }) {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
      <path d="M1.5 8s2.4-4.5 6.5-4.5S14.5 8 14.5 8s-2.4 4.5-6.5 4.5S1.5 8 1.5 8z" fill="none" stroke="currentColor" strokeWidth="1.2" />
      {open ? <circle cx="8" cy="8" r="2" fill="currentColor" /> : <path d="M3 13L13 3" stroke="currentColor" strokeWidth="1.4" />}
    </svg>
  );
}

function LockIcon({ locked }: { locked: boolean }) {
  return (
    <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
      <rect x="3.5" y="7.5" width="9" height="6.5" rx="1" fill="none" stroke="currentColor" strokeWidth="1.2" />
      <path d={locked ? "M5.5 7.5V5.5a2.5 2.5 0 0 1 5 0v2" : "M5.5 7.5V5.5a2.5 2.5 0 0 1 4.9-.7"} fill="none" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

function PlusIcon() {
  return (
    <svg viewBox="0 0 16 16" width="11" height="11" aria-hidden="true">
      <path d="M8 2.5v11M2.5 8h11" stroke="currentColor" strokeWidth="1.8" />
    </svg>
  );
}

/** A small line icon per kind of row (16 px grid, stroked in the row's colour); folders filled. */
const ICONS: Record<OutlineKind, string> = {
  map: "M2.5 4l3.5-1.5 4 1.5 3.5-1.5v9.5l-3.5 1.5-4-1.5-3.5 1.5zM6 2.5v9.5M10 4v9.5",
  folder: "M1.5 4h4.5l1.5 1.5h7v7.5h-13z",
  system: "M1.5 4h4.5l1.5 1.5h7v7.5h-13z",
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
  const filled = kind === "folder" || kind === "system";
  return (
    <svg className={`outliner-icon kind-${kind}`} viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
      <path
        d={ICONS[kind]}
        fill={filled ? "currentColor" : "none"}
        stroke={filled ? "none" : "currentColor"}
        strokeWidth="1.2"
        strokeLinejoin="round"
        strokeLinecap="round"
      />
    </svg>
  );
}
