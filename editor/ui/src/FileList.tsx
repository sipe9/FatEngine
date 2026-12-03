// The project's content files the editor can open, under their folders (the list is sorted
// by name, so each folder's files are together).

import { useCallback, useEffect, useState } from "react";
import type { DocumentState, FileEntry } from "../../schema/ipc";
import { useClient } from "./editor.ts";
import { Button, Panel } from "./kit/index.ts";

interface Props {
  documents: DocumentState[];
  onOpen: (file: string) => void;
  attempt: <T>(work: () => Promise<T>) => Promise<T | undefined>;
}

export function FileList({ documents, onOpen, attempt }: Props) {
  const client = useClient();
  const [files, setFiles] = useState<FileEntry[] | null>(null);
  const [filter, setFilter] = useState("");

  const refresh = useCallback(async () => {
    const listing = await attempt(() => client.files());
    setFiles(listing?.files ?? []);
  }, [attempt, client]);
  useEffect(() => {
    void refresh();
  }, [refresh]);

  const byFile = new Map(documents.map((d) => [d.file, d]));
  const needle = filter.trim().toLowerCase();
  const shown = (files ?? []).filter((f) => f.name.toLowerCase().includes(needle));
  return (
    <Panel
      title="Content"
      className="files"
      actions={
        <Button variant="quiet" id="files:refresh" onClick={() => void refresh()}>
          Refresh
        </Button>
      }
    >
      <input
        className="fe-text filter"
        type="search"
        placeholder="Filter files"
        value={filter}
        data-fe-id="files:filter"
        onChange={(e) => setFilter(e.target.value)}
      />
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
                className={doc === undefined ? "file" : "file open"}
                data-fe-id={`file:${f.name}`}
                title={f.path}
                onClick={() => onOpen(f.path)}
              >
                <span className="file-name">{f.name.slice(folder === "" ? 0 : folder.length + 1)}</span>
                {doc?.dirty && <span className="dirty-mark" title="Unsaved changes" />}
              </button>
            </li>,
          ];
        })}
      </ul>
    </Panel>
  );
}

/** The folder part of a content-relative name ("" at the top). */
function folderOf(name: string): string {
  const slash = name.lastIndexOf("/");
  return slash < 0 ? "" : name.slice(0, slash);
}
