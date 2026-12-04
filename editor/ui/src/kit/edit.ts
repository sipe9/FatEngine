// The one way every control reports a change.
//
// - `preview`: an edit in progress (a drag, a colour picker open). The caller shows it, and
//   the editor folds every preview of one gesture into a single undo step (a merge key).
// - `commit`: the edit is done (released, Enter, focus left, picker closed). A commit with no
//   preview before it is a plain one-step edit.
// - `cancel`: a gesture abandoned (Escape during a drag). Controls send it only after
//   previews; the caller restores the value from before the gesture.

export type EditPhase = "preview" | "commit" | "cancel";

export type OnEdit<T> = (value: T, phase: EditPhase) => void;

/** A vector's edit: also says which `axis` changed when the edit was to one axis alone (so
 *  a multi-selection can set that axis and keep each object's others). */
export type OnVectorEdit = (value: number[], phase: EditPhase, axis?: number) => void;

/** The value a control shows: `mixed` when a multi-selection disagrees. */
export interface Mixed {
  mixed?: boolean;
}
