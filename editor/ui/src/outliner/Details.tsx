// Details: the file chosen in Content (an asset's properties; a map's name, to open it on
// purpose), else the level's properties, as much of them as the Outliner chose (outline.ts):
// the map's own settings (its placements and lights only counted), one category of its
// lighting, one placement or light, or a multi-selection's shared fields. The question about
// a file changed on disk shows here too.

import { isMap } from "../dock/layout.ts";
import { DiskNotice } from "../FileNotices.tsx";
import { DocumentInspector, type Scope } from "../inspector/DocumentInspector.tsx";
import { valueAt } from "../inspector/multi.ts";
import type { Json } from "../inspector/controls.ts";
import { MAP_FOCUS } from "./outline.ts";
import { baseName } from "../text.ts";
import { useWorkbench } from "../workbench.ts";

export function DetailsPanel() {
  const wb = useWorkbench();
  if (wb.chosen !== null) return <ChosenFile file={wb.chosen} />;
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
  // map's own settings, as its row in the Outliner does.
  let scope: Scope = MAP_FOCUS;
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

/** The file chosen in Content: its name and the button that opens it on purpose, then an
 *  asset's properties (open for Details alone until opened in a tab), or for a map what
 *  opening it does. */
function ChosenFile({ file }: { file: string }) {
  const wb = useWorkbench();
  const entry = wb.files?.find((f) => f.path === file);
  const document = wb.documents.find((d) => d.file === file);
  const map = isMap(file);
  const conflict = document === undefined ? undefined : wb.disk.find((c) => c.doc === document.doc);
  const tab = document !== undefined && !map && !wb.tabless.has(file);
  return (
    <div className="dock-panel" data-fe-id="details" data-fe-scope="file">
      <div className="details-file">
        <span className="details-file-name" title={file}>
          {entry?.name ?? baseName(file)}
        </span>
        <button type="button" className="fe-button" data-fe-id="details:open" onClick={() => wb.open(file)}>
          {map ? (document !== undefined && wb.map === document.doc ? "Show the level" : "Open as the level") : tab ? "Show its tab" : "Open in a tab"}
        </button>
      </div>
      {document !== undefined && conflict !== undefined && (
        <DiskNotice
          conflict={conflict}
          document={document}
          onReload={() => wb.reload(document.doc)}
          onKeep={() => wb.keepChanges(document.doc)}
          onClose={() => wb.close(document.doc)}
        />
      )}
      {map ? (
        <p className="outliner-empty">
          A map opens as the level that the Viewport and the Outliner work on. Double-click it in Content, or open it here.
        </p>
      ) : document === undefined ? (
        <p className="outliner-empty">Opening...</p>
      ) : (
        <DocumentInspector key={document.doc} document={document} selection={wb.selection} attempt={wb.attempt} />
      )}
    </div>
  );
}
