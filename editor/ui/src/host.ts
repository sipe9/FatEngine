// The bridge to fe-editor: WebView2's `chrome.webview` carries the IPC messages as strings.
// Outside the editor (a plain browser on the Vite dev server) there is no host.

import { Client } from "./ipc/client.ts";

interface WebView {
  postMessage(message: string): void;
  addEventListener(type: "message", listener: (event: MessageEvent<unknown>) => void): void;
}

declare global {
  interface Window {
    chrome?: { webview?: WebView };
  }
}

/** A client talking to the editor core, or `null` outside fe-editor. */
export function connect(): Client | null {
  const view = window.chrome?.webview;
  if (view === undefined) {
    return null;
  }
  const client = new Client((text) => view.postMessage(text));
  view.addEventListener("message", (event) => {
    if (typeof event.data === "string") {
      client.receive(event.data);
    }
  });
  return client;
}
