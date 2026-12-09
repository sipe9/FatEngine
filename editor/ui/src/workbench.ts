// What the dock's panels share with the app: the open documents, the one showing, the log of
// notices, and the actions panels take. The dock renders panels through React portals inside
// its own tree, so they read this from context like any other component.

import { createContext, useContext } from "react";
import type { DiskConflict, DocumentState, FileEntry, Item, RendererState } from "../../schema/ipc";
import type { Focus } from "./outliner/outline.ts";

export interface LogEntry {
  n: number;
  /** Local time, HH:MM:SS. */
  time: string;
  text: string;
  error: boolean;
}

/** What Details shows for map `doc`: the Outliner row `key` chose, either a part of the map
 *  (`Focus`) or the document's selection (placements and lights, selected from the Outliner). */
export interface DetailsFocus {
  doc: number;
  key: string;
  show: Focus | "selection";
}

export interface Workbench {
  documents: DocumentState[];
  selection: readonly Item[];
  /** The document the toolbar's Save acts on. */
  shown: number | null;
  setShown: (doc: number) => void;
  attempt: <T>(work: () => Promise<T>) => Promise<T | undefined>;
  /** Opens a file on purpose: an asset in a tab of its own, a map as the level. */
  open: (file: string) => void;
  /** The content files with their asset headers (`null` until listed): the Content panel's
   *  list and every asset picker's choices. */
  files: FileEntry[] | null;
  /** The project's files and the engine's content (`Engine/...`; `null` until listed): what
   *  asset pickers offer and references resolve against. */
  assets: FileEntry[] | null;
  /** Every folder under the content folder, by name (empty ones too). */
  folders: readonly string[];
  /** Lists the files again; resolves with the new list. */
  refreshFiles: () => Promise<FileEntry[]>;
  /** Files the content browser moved, renamed (`[old path, new path]`) or deleted (`[old
   *  path, null]`): what was chosen in Content or open for Details alone follows. */
  filesMoved: (moves: readonly [string, string | null][]) => void;
  /** Asks first when the document has unsaved changes. */
  close: (doc: number) => void;
  log: readonly LogEntry[];
  clearLog: () => void;
  /** Open documents whose files changed on disk, waiting for a decision. */
  disk: readonly DiskConflict[];
  /** Reloads a document from its file (one undoable edit). */
  reload: (doc: number) => void;
  /** Keeps the editor's version of a document whose file changed. */
  keepChanges: (doc: number) => void;
  /** The level: the map the Viewport, Outliner and Details work on (the map opened or chosen
   *  last, while it is open; else the last open map). */
  map: number | null;
  /** Makes an open map the level. */
  showMap: (doc: number) => void;
  /** What Details shows of the level; `null` or another map's: the level's own settings. */
  focus: DetailsFocus | null;
  /** Chooses what Details shows of the level, leaving the Content file chosen. */
  setFocus: (focus: DetailsFocus | null) => void;
  /** The viewports' renderer. */
  renderer: RendererState;
  /** The file chosen in Content (one click), which Details shows instead of the level until
   *  the Outliner or a viewport chooses something; `null`: the level. */
  chosen: string | null;
  /** Chooses a file in Content: an asset opens for Details alone (no tab); a map only opens
   *  on purpose (`open`). `null` goes back to the level. */
  choose: (file: string | null) => void;
  /** Files open for Details alone: their documents have no tab. */
  tabless: ReadonlySet<string>;
}

export const WorkbenchContext = createContext<Workbench | null>(null);

export function useWorkbench(): Workbench {
  const wb = useContext(WorkbenchContext);
  if (wb === null) throw new Error("outside the workbench");
  return wb;
}
