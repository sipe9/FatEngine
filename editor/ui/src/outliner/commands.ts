// Commands on a map's placements and lights that the Outliner, the Edit menu and shortcuts
// share: apply the Outliner's edits (edits.ts) as one undo step, delete and duplicate the
// selection.

import type { Item, JsonValue } from "../../../schema/ipc";
import type { Json } from "../inspector/controls.ts";
import type { Client } from "../ipc/client.ts";
import { deleteEntities, duplicateEntities, type Op } from "./edits.ts";

type Attempt = <T>(work: () => Promise<T>) => Promise<T | undefined>;

const ENTITY = /^\/settings\/(scenes|lighting\/lights)\/\d+$/;

/** The placements and lights selected in `doc`, by pointer. */
export function selectedEntities(selection: readonly Item[], doc: number): string[] {
  return selection.filter((s) => s.doc === doc && ENTITY.test(s.path)).map((s) => s.path);
}

/** Applies `ops` to `doc` as one undo step; false when refused (reported) or nothing to do. */
export async function applyOps(client: Client, attempt: Attempt, doc: number, ops: readonly Op[]): Promise<boolean> {
  if (ops.length === 0) return false;
  const done = await attempt(async () => {
    await client.execute("doc.apply", { doc, ops: ops as unknown as JsonValue });
    return true;
  });
  return done === true;
}

/** Deletes the selected placements and lights of `doc`. */
export async function deleteSelected(client: Client, attempt: Attempt, doc: number, selection: readonly Item[]): Promise<void> {
  const paths = selectedEntities(selection, doc);
  if (paths.length === 0) return;
  await attempt(() => client.execute("selection.clear", {}));
  await applyOps(client, attempt, doc, deleteEntities(paths));
}

/** Duplicates the selected placements and lights of `doc` and selects the copies. */
export async function duplicateSelected(client: Client, attempt: Attempt, doc: number, root: Json, selection: readonly Item[]): Promise<void> {
  const { ops, added } = duplicateEntities(root, selectedEntities(selection, doc));
  if (await applyOps(client, attempt, doc, ops)) {
    await attempt(() => client.execute("selection.set", { items: added.map((path) => ({ doc, path })) }));
  }
}
