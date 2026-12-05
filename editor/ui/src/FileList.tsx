// The project's content files the editor can open, under their folders (the list is sorted
// by name, so each folder's files are together). A click chooses a file (Details shows it); a
// double-click opens it: an asset in a tab of its own, a map as the level.

import { useState } from "react";
import type { DocumentState, FileEntry } from "../../schema/ipc";
import { IconButton } from "./kit/index.ts";

interface Props {
  documents: DocumentState[];
  /** `null` until listed. */
  files: FileEntry[] | null;
  /** The file chosen, by path. */
  chosen: string | null;
  onChoose: (file: string) => void;
  onOpen: (file: string) => void;
  onRefresh: () => void;
}

export function FileList({ documents, files, chosen, onChoose, onOpen, onRefresh }: Props) {
  const [filter, setFilter] = useState("");

  const byFile = new Map(documents.map((d) => [d.file, d]));
  const needle = filter.trim().toLowerCase();
  const shown = (files ?? []).filter((f) => f.name.toLowerCase().includes(needle));
  return (
    <div className="files">
      <div className="files-bar">
        <input
          className="fe-text filter"
          type="search"
          placeholder="Filter files"
          value={filter}
          data-fe-id="files:filter"
          onChange={(e) => setFilter(e.target.value)}
        />
        <IconButton icon="refresh" label="Refresh the list" id="files:refresh" onClick={onRefresh} />
      </div>
      <ul className="file-list" role="listbox" aria-label="Content files">
        {files === null && <li className="dim">Listing...</li>}
        {files !== null && shown.length === 0 && <li className="dim">No files</li>}
        {shown.map((f, i) => {
          const doc = byFile.get(f.path);
          const folder = folderOf(f.name);
          const heading = i === 0 || folderOf(shown[i - 1]?.name ?? "") !== folder;
          return [
            heading && (
              <li key={`folder:${folder}`} className="folder" title={folder}>
                {folder === "" ? "/" : folder}
              </li>
            ),
            <li key={f.path}>
              <button
                type="button"
                className={["file", doc === undefined ? "" : "open", f.path === chosen ? "chosen" : ""].join(" ")}
                aria-pressed={f.path === chosen}
                data-fe-id={`file:${f.name}`}
                title={`${f.path}
Double-click to open`}
                onClick={() => onChoose(f.path)}
                onDoubleClick={() => onOpen(f.path)}
              >
                <span className="file-name">{f.name.slice(folder === "" ? 0 : folder.length + 1)}</span>
                {doc?.dirty && <span className="dirty-mark" title="Unsaved changes" />}
              </button>
            </li>,
          ];
        })}
      </ul>
    </div>
  );
}

/** The folder part of a content-relative name ("" at the top). */
function folderOf(name: string): string {
  const slash = name.lastIndexOf("/");
  return slash < 0 ? "" : name.slice(0, slash);
}
