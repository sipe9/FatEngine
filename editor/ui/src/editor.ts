// React's view of the client: the mirrored state, and notices for the status bar.

import { createContext, useContext, useSyncExternalStore } from "react";
import type { Client } from "./ipc/client.ts";
import type { State } from "./ipc/mirror.ts";

export const ClientContext = createContext<Client | null>(null);

export function useClient(): Client {
  const client = useContext(ClientContext);
  if (client === null) {
    throw new Error("no editor client");
  }
  return client;
}

/** The mirrored state; re-renders on each change. */
export function useEditorState(): State | null {
  const client = useClient();
  return useSyncExternalStore(
    (onChange) => client.subscribe(onChange),
    () => client.state,
  );
}

/** A line for the status bar. */
export interface Notice {
  text: string;
  error: boolean;
}
