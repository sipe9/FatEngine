// Details: the level's properties, as much of them as the Outliner chose (outline.ts): the
// whole map, one category of its lighting, one placement or light, or a multi-selection's
// shared fields. The map's question about a change on disk shows here too.

import { DiskNotice } from "../FileNotices.tsx";
import { DocumentInspector, type Scope } from "../inspector/DocumentInspector.tsx";
import { valueAt } from "../inspector/multi.ts";
import type { Json } from "../inspector/controls.ts";
import { useWorkbench } from "../workbench.ts";

export function DetailsPanel() {
  const wb = useWorkbench();
  const document = wb.documents.find((d) => d.doc === wb.map);
  if (document === undefined) {
    return (
      <div className="dock-panel">
        <p className="outliner-empty">Choose something in the Outliner to see its properties.</p>
      </div>
    );
  }
  const doc = document.doc;
  const selected = wb.selection.some((s) => s.doc === doc);
  const focus = wb.focus?.doc === doc ? wb.focus.show : null;
  // A choice that no longer applies (the selection emptied, the entry was removed) shows the
  // whole map.
  let scope: Scope = { kind: "all" };
  if (focus === "selection") {
    if (selected) scope = { kind: "selection" };
  } else if (focus !== null && (focus.kind !== "entry" || valueAt(document.root as Json, focus.path) !== undefined)) {
    scope = focus;
  }
  const conflict = wb.disk.find((c) => c.doc === doc);
  return (
    <div className="dock-panel" data-fe-id="details" data-fe-scope={scope.kind}>
      {conflict !== undefined && (
        <DiskNotice
          conflict={conflict}
          document={document}
          onReload={() => wb.reload(doc)}
          onKeep={() => wb.keepChanges(doc)}
          onClose={() => wb.close(doc)}
        />
      )}
      <DocumentInspector key={doc} document={document} selection={wb.selection} attempt={wb.attempt} scope={scope} />
    </div>
  );
}
