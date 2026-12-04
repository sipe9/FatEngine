// What the core knows about files that needs a decision: autosaved changes a crashed session
// left to recover (a strip under the toolbar), and a document whose file changed on disk (a
// strip at the top of its panel).

import type { DiskConflict, DocumentState, RecoveryEntry } from "../../schema/ipc";
import { Button } from "./kit/index.ts";
import { baseName } from "./text.ts";

export function RecoveryBanner(props: { entries: readonly RecoveryEntry[]; onRecover: () => void; onDiscard: () => void }) {
  const { entries, onRecover, onDiscard } = props;
  const changed = entries.filter((e) => e.disk_changed);
  return (
    <div className="file-notice recovery" role="alert" data-fe-id="recovery">
      <span className="file-notice-text">
        The editor did not close cleanly. Unsaved changes to{" "}
        {entries.length === 1 ? "1 file" : `${entries.length} files`} can be recovered:{" "}
        <span className="file-notice-files">{entries.map((e) => baseName(e.file)).join(", ")}</span>.
        {changed.length > 0 && (
          <>
            {" "}
            {changed.map((e) => baseName(e.file)).join(", ")} changed on disk since; recovering replaces that
            version.
          </>
        )}
      </span>
      <Button variant="primary" id="recovery:recover" onClick={onRecover}>
        Recover
      </Button>
      <Button id="recovery:discard" onClick={onDiscard}>
        Discard
      </Button>
    </div>
  );
}

export function DiskNotice(props: {
  conflict: DiskConflict;
  document: DocumentState;
  onReload: () => void;
  onKeep: () => void;
  onClose: () => void;
}) {
  const { conflict, document, onReload, onKeep, onClose } = props;
  if (conflict.change === "deleted") {
    return (
      <div className="file-notice" role="alert" data-fe-id="disk">
        <span className="file-notice-text">This file was deleted on disk.</span>
        <Button id="disk:close" onClick={onClose}>
          Close
        </Button>
        <Button id="disk:keep" title="Saving writes the file again" onClick={onKeep}>
          Keep
        </Button>
      </div>
    );
  }
  // Modified: with unsaved changes, or (clean) a new version that did not load.
  const text = document.dirty
    ? "This file changed on disk while it had unsaved changes."
    : "This file changed on disk, and the new version does not load.";
  return (
    <div className="file-notice" role="alert" data-fe-id="disk">
      <span className="file-notice-text">{text}</span>
      <Button variant="primary" id="disk:reload" title="Undo brings the editor's version back" onClick={onReload}>
        {document.dirty ? "Reload from disk" : "Try again"}
      </Button>
      <Button id="disk:keep" title="Saving writes over the file" onClick={onKeep}>
        {document.dirty ? "Keep my changes" : "Keep this version"}
      </Button>
    </div>
  );
}
