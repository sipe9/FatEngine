import type { DocumentState } from "../../schema/ipc";
import { baseName } from "./text.ts";

interface Props {
  documents: DocumentState[];
  shown: number | null;
  onShow: (doc: number) => void;
  onClose: (doc: number) => void;
}

export function DocumentTabs({ documents, shown, onShow, onClose }: Props) {
  if (documents.length === 0) {
    return null;
  }
  return (
    <div className="tabs" role="tablist">
      {documents.map((d) => (
        <div
          key={d.doc}
          className={d.doc === shown ? "tab shown" : "tab"}
          role="tab"
          aria-selected={d.doc === shown}
          data-fe-id={`tab:${d.doc}`}
          data-fe-dirty={d.dirty}
          title={d.file}
        >
          <button type="button" className="tab-label" onClick={() => onShow(d.doc)}>
            {baseName(d.file)}
            {d.dirty && <span className="dirty-mark" title="Unsaved changes" />}
          </button>
          <button
            type="button"
            className="tab-close"
            aria-label={`Close ${baseName(d.file)}`}
            title={d.dirty ? "Close, discarding unsaved changes" : "Close"}
            onClick={() => onClose(d.doc)}
          >
            ×
          </button>
        </div>
      ))}
    </div>
  );
}
