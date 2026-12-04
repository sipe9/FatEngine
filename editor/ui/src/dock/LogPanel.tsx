// The Output Log: every notice the status bar has shown this session, newest last, errors in
// the error colour. The status bar shows only the latest.

import { useEffect, useRef } from "react";
import { IconButton } from "../kit/index.ts";
import { shortenPaths } from "../text.ts";
import { useWorkbench } from "../workbench.ts";

export function LogPanel() {
  const { log, clearLog, documents } = useWorkbench();
  const lines = useRef<HTMLOListElement>(null);
  // Scrolls the list alone to its end. (scrollIntoView would also scroll every clipping
  // ancestor, and could move the whole dock under a click in progress.)
  useEffect(() => {
    const el = lines.current;
    if (el !== null) el.scrollTop = el.scrollHeight;
  }, [log.length]);
  return (
    <div className="log">
      <div className="log-bar">
        <span className="log-count">{log.length === 1 ? "1 message" : `${log.length} messages`}</span>
        <IconButton icon="remove" label="Clear the log" id="log:clear" onClick={clearLog} disabled={log.length === 0} />
      </div>
      <ol ref={lines} className="log-lines" data-fe-id="log">
        {log.length === 0 && (
          <li className="log-empty">{documents.length === 0 ? "Open a file from the Content panel to edit it." : "No messages."}</li>
        )}
        {log.map((e) => (
          <li key={e.n} className={e.error ? "log-line error" : "log-line"} title={e.text}>
            <span className="log-time">{e.time}</span>
            {shortenPaths(e.text)}
          </li>
        ))}
      </ol>
    </div>
  );
}
