// The Output Log: every notice the status bar has shown this session, newest last, errors in
// the error colour. The status bar shows only the latest.

import { useEffect, useRef } from "react";
import { IconButton } from "../kit/index.ts";
import { shortenPaths } from "../text.ts";
import { useWorkbench } from "../workbench.ts";

export function LogPanel() {
  const { log, clearLog, documents } = useWorkbench();
  const end = useRef<HTMLLIElement>(null);
  // A block body: scrollIntoView returns a promise in current Chromium, and React would take
  // a returned value for the effect's cleanup.
  useEffect(() => {
    end.current?.scrollIntoView({ block: "nearest" });
  }, [log.length]);
  return (
    <div className="log">
      <div className="log-bar">
        <span className="log-count">{log.length === 1 ? "1 message" : `${log.length} messages`}</span>
        <IconButton icon="remove" label="Clear the log" id="log:clear" onClick={clearLog} disabled={log.length === 0} />
      </div>
      <ol className="log-lines" data-fe-id="log">
        {log.length === 0 && (
          <li className="log-empty">{documents.length === 0 ? "Open a file from the Content panel to edit it." : "No messages."}</li>
        )}
        {log.map((e) => (
          <li key={e.n} className={e.error ? "log-line error" : "log-line"} title={e.text}>
            <span className="log-time">{e.time}</span>
            {shortenPaths(e.text)}
          </li>
        ))}
        <li ref={end} aria-hidden="true" />
      </ol>
    </div>
  );
}
