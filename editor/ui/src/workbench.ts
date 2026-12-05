// What the dock's panels share with the app: the open documents, the one showing, the log of
// notices, and the actions panels take. The dock renders panels through React portals inside
// its own tree, so they read this from context like any other component.

import { createContext, useContext } from "react";
import type { DiskConflict, DocumentState, FileEntry, Item, RendererState } from "../../schema/ipc";

export interface LogEntry {
  n: number;
  /** Local time, HH:MM:SS. */
  time: string;
  text: string;
  error: boolean;
}

export interface Workbench {
  documents: DocumentState[];
  selection: readonly Item[];
  /** The document the toolbar's Save acts on. */
  shown: number | null;
  setShown: (doc: number) => void;
  attempt: <T>(work: () => Promise<T>) => Promise<T | undefined>;
  open: (file: string) => void;
  /** The content files with their asset headers (`null` until listed): the Content panel's
   *  list and every asset picker's choices. */
  files: FileEntry[] | null;
  /** Lists the files again. */
  refreshFiles: () => void;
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
  /** The map the viewport shows: the map document shown last, while it is open. */
  map: number | null;
  /** The viewports' renderer. */
  renderer: RendererState;
}

export const WorkbenchContext = createContext<Workbench | null>(null);

export function useWorkbench(): Workbench {
  const wb = useContext(WorkbenchContext);
  if (wb === null) throw new Error("outside the workbench");
  return wb;
}
