// The content browser: the project's content folder as a folder tree beside the open
// folder's items, shown as a grid of tiles (a size slider) or a list.
// - A toolbar: Add (a new folder, a new map, material or scene), a search across every folder,
//   Filter (kinds of asset), the view and the tile size.
// - A click chooses a file (Details shows it), Ctrl adds and Shift runs; a double-click opens a
//   file (a map as the level) or enters a folder.
// - Rename in place (F2, or the context menu), duplicate (Ctrl+D), delete (Delete: to the
//   recycle bin, naming what still uses it), drag onto a folder to move. Files an import made
//   cannot be renamed, moved or deleted here (the importer owns them).
// The core does the file work (`content.rs`); open documents follow their files.

import "./content.css";

import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import type { FileEntry, JsonValue } from "../../../schema/ipc";
import { isMap } from "../dock/layout.ts";
import { useClient } from "../editor.ts";
import { confirmDanger, IconButton, type MenuEntry, MenuButton, useContextMenu } from "../kit/index.ts";
import { useWorkbench } from "../workbench.ts";
import {
  ancestors,
  badName,
  baseOf,
  canMoveInto,
  childFolders,
  freshName,
  itemsOf,
  KINDS,
  type KindId,
  kindOf,
  movedPaths,
  NEW_ASSETS,
  newInstance,
  parentOf,
  renamed,
  takenNames,
} from "./content.ts";

const STORE = "fe:content";

interface Saved {
  folder: string;
  view: "grid" | "list";
  size: number;
  hidden: KindId[];
}

function load(): Saved {
  const fallback: Saved = { folder: "", view: "grid", size: 84, hidden: [] };
  try {
    const saved = JSON.parse(localStorage.getItem(STORE) ?? "{}") as Partial<Saved>;
    return {
      folder: typeof saved.folder === "string" ? saved.folder : fallback.folder,
      view: saved.view === "list" ? "list" : "grid",
      size: typeof saved.size === "number" ? Math.min(160, Math.max(56, saved.size)) : fallback.size,
      hidden: Array.isArray(saved.hidden) ? saved.hidden.filter((k): k is KindId => KINDS.some((x) => x.id === k)) : [],
    };
  } catch {
    return fallback;
  }
}

/** A drag of items: what moves and the folder it would go into. */
interface Drag {
  x: number;
  y: number;
  moving: boolean;
  names: string[];
  target?: string;
}

export function ContentBrowser() {
  const wb = useWorkbench();
  const client = useClient();
  const files = wb.files ?? [];
  const saved = useMemo(load, []);
  const [folder, setFolder] = useState(saved.folder);
  const [view, setView] = useState(saved.view);
  const [size, setSize] = useState(saved.size);
  const [hidden, setHidden] = useState<ReadonlySet<KindId>>(new Set(saved.hidden));
  const [search, setSearch] = useState("");
  // Picked items (files and folders, by name), the last one the anchor of Shift runs.
  const [picked, setPicked] = useState<string[]>([]);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set(ancestors(saved.folder)));
  const [dropOn, setDropOn] = useState<string | null>(null);
  const [ghost, setGhost] = useState<{ x: number; y: number; text: string } | null>(null);
  const drag = useRef<Drag | null>(null);
  const justDragged = useRef(false);
  const menu = useContextMenu("content:menu");
  const panel = useRef<HTMLDivElement>(null);

  // A folder that went away (deleted, renamed outside): back to the nearest that is there.
  const known = new Set(wb.folders);
  const here = folder === "" || known.has(folder) || wb.files === null ? folder : (ancestors(folder).reverse().find((f) => known.has(f)) ?? "");
  useEffect(() => {
    try {
      localStorage.setItem(STORE, JSON.stringify({ folder: here, view, size, hidden: [...hidden] } satisfies Saved));
    } catch {
      // Storage full or off: the browser only forgets its place.
    }
  }, [here, view, size, hidden]);

  const items = itemsOf(files, wb.folders, here, search, hidden);
  const order = [...items.folders, ...items.files.map((f) => f.name)];
  const byName = new Map(files.map((f) => [f.name, f]));
  const open = new Map(wb.documents.map((d) => [d.file, d]));
  const managedIn = (name: string): string | undefined => {
    const own = byName.get(name)?.managed ?? undefined;
    if (own !== undefined) return own;
    return files.find((f) => f.name.startsWith(`${name}/`) && f.managed)?.managed ?? undefined;
  };

  const enter = (f: string) => {
    setFolder(f);
    setSearch("");
    setPicked([]);
    setExpanded((old) => new Set([...old, ...ancestors(parentOf(f))]));
  };

  /** Runs a file operation, lists the files again and returns its result with the new list. */
  const run = async <T,>(work: () => Promise<T>): Promise<{ result: T; after: FileEntry[] } | undefined> => {
    // Wrapped: a void result is still a success (`attempt` gives undefined for a failure).
    const done = await wb.attempt(async () => ({ value: await work() }));
    const after = await wb.refreshFiles();
    if (done === undefined) return undefined;
    return { result: done.value, after };
  };

  const reportProblem = (why: string) =>
    void wb.attempt(async () => {
      throw new Error(why);
    });

  const pick = (name: string, e: { ctrlKey: boolean; shiftKey: boolean }) => {
    let next: string[];
    if (e.shiftKey && picked.length > 0) {
      const anchor = order.indexOf(picked[picked.length - 1] ?? "");
      const at = order.indexOf(name);
      const [a, b] = anchor < at ? [anchor, at] : [at, anchor];
      next = anchor < 0 ? [name] : [...order.slice(a, b + 1).filter((n) => n !== picked.at(-1)), picked.at(-1) ?? name];
    } else if (e.ctrlKey) {
      next = picked.includes(name) ? picked.filter((n) => n !== name) : [...picked, name];
    } else {
      next = [name];
    }
    setPicked(next);
    const file = byName.get(name);
    if (file !== undefined && next.includes(name)) wb.choose(file.path);
  };

  const newFolder = async (parent: string) => {
    const name = freshName(takenNames(files, wb.folders), parent, "New Folder");
    const done = await run(() => client.createFolder(name));
    if (done === undefined) return;
    if (parent !== here) enter(parent);
    setPicked([name]);
    setRenaming(name);
  };

  const newAsset = async (parent: string, kind: { base: string; ext: string; root: JsonValue }) => {
    const name = freshName(takenNames(files, wb.folders), parent, kind.base, kind.ext);
    const done = await run(() => client.newAsset(name, kind.root));
    if (done === undefined) return;
    if (parent !== here) enter(parent);
    setPicked([done.result]);
    const file = done.after.find((f) => f.name === done.result);
    if (file !== undefined) wb.choose(file.path);
    setRenaming(done.result);
  };

  const commitRename = async (name: string, text: string) => {
    setRenaming(null);
    const isFolder = !byName.has(name);
    if (text.trim() === baseOf(name) || (!isFolder && text.trim() === baseOf(name).replace(/\.[^.]*$/, ""))) return;
    const why = badName(text);
    if (why !== null) {
      reportProblem(why);
      return;
    }
    const to = renamed(name, text, isFolder);
    const before = files;
    const done = await run(() => client.rename(name, to));
    if (done === undefined) return;
    wb.filesMoved(movedPaths(before, done.after, [[name, done.result]]));
    if (here === name || here.startsWith(`${name}/`)) setFolder(done.result + here.slice(name.length));
    setPicked([done.result]);
  };

  const duplicate = async (names: string[]) => {
    const copies: string[] = [];
    for (const name of names.filter((n) => byName.has(n))) {
      const done = await run(() => client.duplicate(name));
      if (done !== undefined) copies.push(done.result);
    }
    if (copies.length > 0) setPicked(copies);
  };

  const remove = async (names: string[]) => {
    if (names.length === 0) return;
    const owned = names.map(managedIn).find((m) => m !== undefined);
    if (owned !== undefined) {
      reportProblem(`Cannot delete: ${owned} made what is picked, and owns it`);
      return;
    }
    const users = (await wb.attempt(() => client.references(names))) ?? [];
    const what = names.length === 1 ? baseOf(names[0] ?? "") : `${names.length} items`;
    const body: ReactNode = (
      <>
        <p>
          Delete {what}? {names.some((n) => !byName.has(n)) ? "Folders go with everything inside. " : ""}It goes to the recycle bin.
        </p>
        {users.length > 0 && (
          <>
            <p className="warn">Still used by {users.length === 1 ? "this file" : `these ${users.length} files`}, whose references would break:</p>
            <ul className="dialog-list" data-fe-id="dialog:users">
              {users.slice(0, 8).map((u) => (
                <li key={u}>{u}</li>
              ))}
              {users.length > 8 && <li className="dim">and {users.length - 8} more</li>}
            </ul>
          </>
        )}
      </>
    );
    if (!(await confirmDanger(`Delete ${what}`, body, "Delete"))) return;
    const before = files;
    const done = await run(() => client.deleteFiles(names));
    if (done === undefined) return;
    wb.filesMoved(movedPaths(before, done.after, names.map((n) => [n, null])));
    setPicked([]);
  };

  const moveInto = async (names: string[], target: string) => {
    if (!canMoveInto(names, target)) return;
    const owned = names.map(managedIn).find((m) => m !== undefined);
    if (owned !== undefined) {
      reportProblem(`Cannot move: ${owned} made what is picked, and owns it`);
      return;
    }
    const before = files;
    const done = await run(() => client.move(names, target));
    if (done === undefined) return;
    wb.filesMoved(
      movedPaths(
        before,
        done.after,
        names.map((n, i) => [n, done.result[i] ?? null]),
      ),
    );
    setPicked(done.result);
  };

  const copyPath = (name: string) => {
    void navigator.clipboard?.writeText(name).catch(() => reportProblem("The clipboard refused the path"));
  };

  const createEntries = (parent: string): MenuEntry[] =>
    NEW_ASSETS.map((a) => {
      const kind = KINDS.find((k) => k.id === a.kind);
      return { kind: "item", id: `new-${a.kind}`, label: kind?.label ?? a.kind, onSelect: () => void newAsset(parent, a) };
    });

  const addEntries = (parent: string): MenuEntry[] => [
    { kind: "item", id: "new-folder", label: "New folder", onSelect: () => void newFolder(parent) },
    { kind: "separator" },
    { kind: "heading", label: "Create" },
    ...createEntries(parent),
  ];

  /** The picked names a menu or key acts on: the picked ones when `name` is among them. */
  const targets = (name: string) => (picked.includes(name) ? picked : [name]);

  const fileMenu = (name: string): MenuEntry[] => {
    const names = targets(name);
    const file = byName.get(name);
    const owned = names.map(managedIn).find((m) => m !== undefined);
    const ownedNote = owned === undefined ? "" : ` (made by ${owned})`;
    const instance = names.length === 1 && file !== undefined ? newInstance(file) : undefined;
    return [
      { kind: "item", id: "open", label: file !== undefined && isMap(file.name) ? "Open as the level" : "Open", onSelect: () => file !== undefined && wb.open(file.path) },
      ...(instance === undefined
        ? []
        : [{ kind: "item", id: "new-instance", label: "New instance", onSelect: () => void newAsset(parentOf(name), instance) } as const]),
      { kind: "separator" },
      { kind: "item", id: "rename", label: `Rename${ownedNote}`, shortcut: "F2", disabled: names.length !== 1 || owned !== undefined, onSelect: () => setRenaming(name) },
      { kind: "item", id: "duplicate", label: "Duplicate", shortcut: "Ctrl+D", onSelect: () => void duplicate(names) },
      { kind: "item", id: "delete", label: `Delete${ownedNote}`, shortcut: "Delete", danger: true, disabled: owned !== undefined, onSelect: () => void remove(names) },
      { kind: "separator" },
      { kind: "item", id: "copy-path", label: "Copy path", onSelect: () => copyPath(name) },
    ];
  };

  const folderMenu = (name: string): MenuEntry[] => {
    const names = targets(name);
    const owned = names.map(managedIn).find((m) => m !== undefined);
    const ownedNote = owned === undefined ? "" : ` (holds what ${owned} made)`;
    return [
      { kind: "item", id: "open", label: "Open", onSelect: () => enter(name) },
      { kind: "item", id: "new-folder", label: "New folder", onSelect: () => void newFolder(name) },
      { kind: "submenu", id: "create", label: "Create", entries: createEntries(name) },
      { kind: "separator" },
      { kind: "item", id: "rename", label: `Rename${ownedNote}`, shortcut: "F2", disabled: names.length !== 1 || owned !== undefined, onSelect: () => setRenaming(name) },
      { kind: "item", id: "delete", label: `Delete${ownedNote}`, shortcut: "Delete", danger: true, disabled: owned !== undefined, onSelect: () => void remove(names) },
      { kind: "separator" },
      { kind: "item", id: "copy-path", label: "Copy path", onSelect: () => copyPath(name) },
    ];
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.target instanceof HTMLInputElement || renaming !== null) return;
    const last = picked.at(-1);
    let handled = true;
    if (e.key === "Delete") void remove(picked);
    else if (e.key === "F2" && picked.length === 1 && last !== undefined && managedIn(last) === undefined) setRenaming(last);
    else if (e.key === "d" && e.ctrlKey) void duplicate(picked);
    else if (e.key === "a" && e.ctrlKey) setPicked(order);
    else if (e.key === "Enter" && last !== undefined) {
      const file = byName.get(last);
      if (file !== undefined) wb.open(file.path);
      else enter(last);
    } else if (e.key === "Backspace" && here !== "" && search === "") enter(parentOf(here));
    else handled = false;
    if (handled) {
      // Not the level's Delete and Ctrl+D (App's shortcuts on the window).
      e.preventDefault();
      e.stopPropagation();
    }
  };

  // Dragging items onto folders (the tree, folder tiles, the path): pointer events.
  const startDrag = (name: string, e: React.PointerEvent) => {
    if (e.button !== 0 || renaming !== null) return;
    drag.current = { x: e.clientX, y: e.clientY, moving: false, names: targets(name) };
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  const moveDrag = (e: React.PointerEvent) => {
    const d = drag.current;
    if (d === null) return;
    if (!d.moving && Math.hypot(e.clientX - d.x, e.clientY - d.y) < 5) return;
    d.moving = true;
    const over = document.elementFromPoint(e.clientX, e.clientY)?.closest<HTMLElement>("[data-content-drop]");
    const target = over?.dataset.contentDrop;
    const ok = target !== undefined && canMoveInto(d.names, target);
    d.target = ok ? target : undefined;
    setDropOn(ok ? (target ?? null) : null);
    const what = d.names.length === 1 ? baseOf(d.names[0] ?? "") : `${d.names.length} items`;
    setGhost({ x: e.clientX, y: e.clientY, text: ok ? `Move ${what} to ${target === "" ? "Content" : baseOf(target ?? "")}` : what });
  };
  const endDrag = () => {
    const d = drag.current;
    drag.current = null;
    setDropOn(null);
    setGhost(null);
    if (d === null || !d.moving) return;
    justDragged.current = true;
    setTimeout(() => {
      justDragged.current = false;
    }, 0);
    if (d.target !== undefined) void moveInto(d.names, d.target);
  };
  const cancelDrag = () => {
    drag.current = null;
    setDropOn(null);
    setGhost(null);
  };
  const dragProps = (name: string) => ({
    onPointerDown: (e: React.PointerEvent) => startDrag(name, e),
    onPointerMove: moveDrag,
    onPointerUp: endDrag,
    onPointerCancel: cancelDrag,
  });

  const filterEntries: MenuEntry[] = KINDS.map((k) => ({
    kind: "check",
    id: k.id,
    label: k.plural,
    checked: !hidden.has(k.id),
    onToggle: (on) =>
      setHidden((old) => {
        const next = new Set(old);
        if (on) next.delete(k.id);
        else next.add(k.id);
        return next;
      }),
  }));

  const searching = search.trim() !== "";
  const count = order.length;

  return (
    <div className="content" data-fe-id="content" tabIndex={-1} onKeyDown={onKeyDown} ref={panel}>
      <div className="content-bar">
        <MenuButton
          id="content:add"
          label={
            <>
              <PlusIcon /> Add
            </>
          }
          title={`Add to ${here === "" ? "Content" : here}`}
          entries={addEntries(here)}
        />
        <input
          className="fe-text content-search"
          type="search"
          placeholder="Search Content"
          value={search}
          spellCheck={false}
          data-fe-id="content:search"
          onChange={(e) => setSearch(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") setSearch("");
          }}
        />
        <MenuButton id="content:filter" label={hidden.size === 0 ? "Filter" : `Filter (${KINDS.length - hidden.size})`} entries={filterEntries} />
        <div className="content-views" role="group" aria-label="View">
          <ViewButton on={view === "grid"} glyph="grid" label="Tiles" id="content:view-grid" onClick={() => setView("grid")} />
          <ViewButton on={view === "list"} glyph="list" label="List" id="content:view-list" onClick={() => setView("list")} />
        </div>
        {view === "grid" && (
          <input
            className="content-size"
            type="range"
            min={56}
            max={160}
            step={4}
            value={size}
            aria-label="Tile size"
            title="Tile size"
            data-fe-id="content:size"
            onChange={(e) => setSize(Number(e.target.value))}
          />
        )}
        <IconButton icon="refresh" label="List the files again" id="content:refresh" onClick={() => void wb.refreshFiles()} />
      </div>
      <div className="content-body">
        <div className="content-tree" role="tree" aria-label="Folders">
          <TreeRow
            name=""
            label="Content"
            depth={0}
            hasChildren
            open
            current={here === "" && !searching}
            drop={dropOn === ""}
            onToggle={() => {}}
            onClick={() => enter("")}
            onMenu={(e) => menu.open(e, addEntries(""))}
          />
          {treeRows(wb.folders, expanded).map(({ name, depth, hasChildren }) => (
            <TreeRow
              key={name}
              name={name}
              label={baseOf(name)}
              depth={depth}
              hasChildren={hasChildren}
              open={expanded.has(name)}
              current={here === name && !searching}
              drop={dropOn === name}
              managed={managedIn(name) !== undefined}
              onToggle={() =>
                setExpanded((old) => {
                  const next = new Set(old);
                  if (!next.delete(name)) next.add(name);
                  return next;
                })
              }
              onClick={() => {
                if (!justDragged.current) enter(name);
              }}
              onMenu={(e) => menu.open(e, folderMenu(name))}
              drag={dragProps(name)}
            />
          ))}
        </div>
        <div className="content-main">
          <div className="content-path" data-fe-id="content:path">
            {searching ? (
              <span className="dim">
                {count === 1 ? "1 match" : `${count} matches`} for “{search.trim()}” in every folder
              </span>
            ) : (
              [
                <Crumb key="" name="" label="Content" drop={dropOn === ""} onClick={() => enter("")} />,
                ...ancestors(here).map((a) => [
                  <span key={`sep:${a}`} className="content-sep" aria-hidden="true">
                    ›
                  </span>,
                  <Crumb key={a} name={a} label={baseOf(a)} drop={dropOn === a} onClick={() => enter(a)} />,
                ]),
              ]
            )}
          </div>
          <div
            className={`content-items ${view}`}
            role="listbox"
            aria-multiselectable="true"
            aria-label="Items"
            data-fe-id="content:items"
            style={{ "--tile": `${size}px` } as React.CSSProperties}
            onClick={(e) => {
              if (e.target === e.currentTarget) setPicked([]);
            }}
            onContextMenu={(e) => {
              if (e.target === e.currentTarget) menu.open(e, addEntries(here));
            }}
          >
            {wb.files === null && <p className="content-empty">Listing...</p>}
            {wb.files !== null && count === 0 && (
              <p className="content-empty">{searching ? "Nothing matches." : "This folder is empty. Add a folder or an asset, or drag files here."}</p>
            )}
            {items.folders.map((name) => (
              <Item
                key={name}
                name={name}
                id={`content:folder:${name}`}
                label={baseOf(name)}
                note={searching ? parentOf(name) : "Folder"}
                icon={<FolderIcon />}
                color="#b39250"
                view={view}
                picked={picked.includes(name)}
                drop={dropOn === name}
                dropName={name}
                managed={managedIn(name)}
                renaming={renaming === name}
                onRename={(text) => (text === null ? setRenaming(null) : void commitRename(name, text))}
                onRenameKey={() => panel.current?.focus()}
                onClick={(e) => {
                  if (!justDragged.current) pick(name, e);
                }}
                onDoubleClick={() => enter(name)}
                onMenu={(e) => {
                  if (!picked.includes(name)) setPicked([name]);
                  menu.open(e, folderMenu(name));
                }}
                drag={dragProps(name)}
              />
            ))}
            {items.files.map((f) => {
              const kind = kindOf(f.name);
              const doc = open.get(f.path);
              return (
                <Item
                  key={f.name}
                  name={f.name}
                  id={`file:${f.name}`}
                  label={baseOf(f.name).replace(/\.[^.]*$/, "")}
                  note={searching ? `${kind.label} in ${parentOf(f.name) || "Content"}` : kind.label}
                  icon={<KindIcon path={kind.icon} />}
                  color={kind.color}
                  view={view}
                  picked={picked.includes(f.name)}
                  chosen={wb.chosen === f.path}
                  isOpen={doc !== undefined}
                  dirty={doc?.dirty === true}
                  managed={f.managed ?? undefined}
                  renaming={renaming === f.name}
                  onRename={(text) => (text === null ? setRenaming(null) : void commitRename(f.name, text))}
                  onRenameKey={() => panel.current?.focus()}
                  onClick={(e) => {
                    if (!justDragged.current) pick(f.name, e);
                  }}
                  onDoubleClick={() => wb.open(f.path)}
                  onMenu={(e) => {
                    if (!picked.includes(f.name)) pick(f.name, { ctrlKey: false, shiftKey: false });
                    menu.open(e, fileMenu(f.name));
                  }}
                  drag={dragProps(f.name)}
                />
              );
            })}
          </div>
          <div className="content-status">
            {count === 1 ? "1 item" : `${count} items`}
            {picked.length > 0 && `, ${picked.length} picked`}
          </div>
        </div>
      </div>
      {ghost !== null && (
        <div className="content-ghost" style={{ left: ghost.x + 14, top: ghost.y + 10 }}>
          {ghost.text}
        </div>
      )}
      {menu.menu}
    </div>
  );
}

/** The tree's rows below Content: folders whose parents are all expanded, in order. */
function treeRows(folders: readonly string[], expanded: ReadonlySet<string>): { name: string; depth: number; hasChildren: boolean }[] {
  const out: { name: string; depth: number; hasChildren: boolean }[] = [];
  const walk = (parent: string, depth: number) => {
    for (const f of childFolders(folders, parent)) {
      const hasChildren = folders.some((g) => parentOf(g) === f);
      out.push({ name: f, depth, hasChildren });
      if (hasChildren && expanded.has(f)) walk(f, depth + 1);
    }
  };
  walk("", 1);
  return out;
}

interface DragProps {
  onPointerDown: (e: React.PointerEvent) => void;
  onPointerMove: (e: React.PointerEvent) => void;
  onPointerUp: () => void;
  onPointerCancel: () => void;
}

function TreeRow(props: {
  name: string;
  label: string;
  depth: number;
  hasChildren: boolean;
  open: boolean;
  current: boolean;
  drop: boolean;
  managed?: boolean;
  onToggle: () => void;
  onClick: () => void;
  onMenu: (e: React.MouseEvent) => void;
  drag?: DragProps;
}) {
  const { name, label, depth, hasChildren, open, current, drop, managed, onToggle, onClick, onMenu, drag } = props;
  return (
    <div
      role="treeitem"
      aria-selected={current}
      aria-expanded={hasChildren ? open : undefined}
      className={["content-tree-row", current ? "current" : "", drop ? "drop" : ""].join(" ")}
      data-fe-id={name === "" ? "content:root" : `folder:${name}`}
      data-content-drop={name}
      title={managed ? `${name}\nHolds files an import made` : name === "" ? "The project's content folder" : name}
      style={{ paddingLeft: 4 + depth * 12 }}
      onClick={onClick}
      onContextMenu={onMenu}
      {...drag}
    >
      {hasChildren && name !== "" ? (
        <button
          type="button"
          className="content-twist"
          aria-label={open ? "Collapse" : "Expand"}
          onClick={(e) => {
            e.stopPropagation();
            onToggle();
          }}
          onPointerDown={(e) => e.stopPropagation()}
        >
          <svg viewBox="0 0 16 16" width="10" height="10" aria-hidden="true">
            <path d={open ? "M3 5.5l5 5 5-5" : "M5.5 3l5 5-5 5"} fill="none" stroke="currentColor" strokeWidth="1.6" />
          </svg>
        </button>
      ) : (
        <span className="content-twist" />
      )}
      <FolderIcon small open={current} />
      <span className="content-tree-label">{label}</span>
    </div>
  );
}

function Crumb({ name, label, drop, onClick }: { name: string; label: string; drop: boolean; onClick: () => void }) {
  return (
    <button type="button" className={drop ? "content-crumb drop" : "content-crumb"} data-content-drop={name} data-fe-id={`crumb:${name}`} onClick={onClick}>
      {label}
    </button>
  );
}

function Item(props: {
  name: string;
  id: string;
  label: string;
  note: string;
  icon: ReactNode;
  color: string;
  view: "grid" | "list";
  picked: boolean;
  chosen?: boolean;
  isOpen?: boolean;
  dirty?: boolean;
  drop?: boolean;
  dropName?: string;
  managed?: string;
  renaming: boolean;
  onRename: (text: string | null) => void;
  /** The rename ended by a key (Enter, Escape): the panel takes the keyboard back. */
  onRenameKey: () => void;
  onClick: (e: React.MouseEvent) => void;
  onDoubleClick: () => void;
  onMenu: (e: React.MouseEvent) => void;
  drag: DragProps;
}) {
  const { name, id, label, note, icon, color, view, picked, chosen, isOpen, dirty, drop, dropName, managed, renaming, onRename, onRenameKey, onClick, onDoubleClick, onMenu, drag } = props;
  const title = [name, managed === undefined ? "" : `Made by ${managed}: the importer owns it`, "Double-click to open"].filter((t) => t !== "").join("\n");
  return (
    <div
      role="option"
      aria-selected={picked}
      className={["content-item", picked ? "picked" : "", chosen ? "chosen" : "", isOpen ? "open" : "", drop ? "drop" : ""].join(" ")}
      data-fe-id={id}
      data-content-drop={dropName}
      title={renaming ? undefined : title}
      style={{ "--kind": color } as React.CSSProperties}
      onClick={onClick}
      onDoubleClick={onDoubleClick}
      onContextMenu={onMenu}
      {...drag}
    >
      <div className="content-thumb">
        {icon}
        {managed !== undefined && <span className="content-badge" title={`Made by ${managed}`} />}
      </div>
      <div className="content-text">
        {renaming ? (
          <RenameField initial={label} id={`${id}:rename`} onDone={onRename} onKeyDone={onRenameKey} />
        ) : (
          <span className="content-name">
            {label}
            {dirty && <span className="dirty-mark" title="Unsaved changes" />}
          </span>
        )}
        <span className="content-note">{note}</span>
      </div>
    </div>
  );
}

/** A name typed in place: Enter or leaving the field keeps it, Escape gives up (`null`). */
function RenameField({ initial, id, onDone, onKeyDone }: { initial: string; id: string; onDone: (value: string | null) => void; onKeyDone: () => void }) {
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
      className="fe-text content-rename"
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
        else return;
        onKeyDone();
      }}
      onBlur={(e) => finish(e.currentTarget.value)}
    />
  );
}

function ViewButton({ on, glyph, label, id, onClick }: { on: boolean; glyph: "grid" | "list"; label: string; id: string; onClick: () => void }) {
  return (
    <button type="button" className={on ? "content-view on" : "content-view"} aria-pressed={on} aria-label={label} title={label} data-fe-id={id} onClick={onClick}>
      <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
        <path d={glyph === "grid" ? "M3 3h4v4H3zM9 3h4v4H9zM3 9h4v4H3zM9 9h4v4H9z" : "M3 4h10M3 8h10M3 12h10"} fill="none" stroke="currentColor" strokeWidth="1.3" />
      </svg>
    </button>
  );
}

function PlusIcon() {
  return (
    <svg viewBox="0 0 16 16" width="11" height="11" aria-hidden="true">
      <path d="M8 2.5v11M2.5 8h11" stroke="currentColor" strokeWidth="1.8" />
    </svg>
  );
}

function FolderIcon({ small, open }: { small?: boolean; open?: boolean }) {
  return (
    <svg className={small ? "content-folder-icon small" : "content-folder-icon"} viewBox="0 0 16 16" aria-hidden="true">
      <path d={open ? "M1.5 4h4.5l1.5 1.5h7v1.5H4.5L2.5 13h-1zM4.5 7h10.5l-2 6H2.5z" : "M1.5 4h4.5l1.5 1.5h7v7.5h-13z"} fill="currentColor" />
    </svg>
  );
}

function KindIcon({ path }: { path: string }) {
  return (
    <svg className="content-kind-icon" viewBox="0 0 16 16" aria-hidden="true">
      <path d={path} fill="none" stroke="currentColor" strokeWidth="1.1" strokeLinejoin="round" strokeLinecap="round" />
    </svg>
  );
}
