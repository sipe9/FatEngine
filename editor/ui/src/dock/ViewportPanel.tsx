// The viewport: a transparent hole the host fills with the runtime renderer's picture of the
// map shown last (see viewports.ts). Until there is a picture, a line in the hole says why.

import { useEffect, useRef } from "react";
import { baseName } from "../text.ts";
import { registerViewport, unregisterViewport } from "../viewports.ts";
import { useWorkbench } from "../workbench.ts";

/** The main viewport's id (the core keeps a viewport's camera and GPU state by id). */
export const MAIN_VIEWPORT = "main";

export function ViewportPanel() {
  const wb = useWorkbench();
  const hole = useRef<HTMLDivElement>(null);
  const map = wb.map;

  useEffect(() => {
    const element = hole.current;
    if (element === null) return;
    registerViewport(MAIN_VIEWPORT, element, map);
    return () => unregisterViewport(MAIN_VIEWPORT);
  }, [map]);

  const file = wb.documents.find((d) => d.doc === map)?.file;
  const r = wb.renderer;
  const message =
    file === undefined
      ? "Open a map to see it here"
      : r.state === "starting"
        ? "Starting the renderer..."
        : r.state === "unavailable"
          ? `No viewport: ${r.reason}`
          : null;
  const live = file !== undefined && r.state === "ready";

  return (
    <div className={live ? "viewport live" : "viewport"} ref={hole} data-fe-id="viewport:main" data-fe-map={file === undefined ? undefined : baseName(file)} data-fe-renderer={r.state}>
      {message !== null && <p className="viewport-message">{message}</p>}
    </div>
  );
}
