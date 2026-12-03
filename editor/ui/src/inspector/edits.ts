// Turns the kit's edit phases into core commands, so a whole gesture is one undo step:
//
// - preview: `execute` with a merge key; later previews of the same gesture merge into that
//   step. While one is in flight, newer previews replace the queued one (a fast drag sends
//   only what the core can keep up with).
// - commit: `execute` (merging into the previews, if any), then `seal`.
// - cancel: `undo`, when a preview made a step, back to the value before the gesture.
//
// Calls run one at a time, in order. Pure: tested under Node with a fake core.

import type { EditPhase } from "../kit/edit.ts";

export interface Core {
  execute(command: string, args: unknown, mergeKey?: string): Promise<unknown>;
  seal(): Promise<void>;
  undo(): Promise<unknown>;
}

interface Gesture {
  key: string;
  /** A preview succeeded, so the core has an undo step for this gesture. */
  made: boolean;
  /** The newest preview not yet sent. */
  queued: { command: string; args: unknown } | null;
}

export class Edits {
  private chain: Promise<void> = Promise.resolve();
  private gesture: Gesture | null = null;
  private readonly core: Core;
  private readonly report: (error: unknown) => void;

  /** `report` gets each refusal (the inspector shows it in the status bar). */
  constructor(core: Core, report: (error: unknown) => void) {
    this.core = core;
    this.report = report;
  }

  /** `key` names what the gesture edits (document and path); it is the merge key. */
  edit(key: string, command: string, args: unknown, phase: EditPhase): void {
    if (phase === "preview") this.preview(key, command, args);
    else if (phase === "commit") this.commit(key, command, args);
    else this.cancel(key);
  }

  /** Resolves when every call made so far has finished. */
  idle(): Promise<void> {
    return this.chain;
  }

  private preview(key: string, command: string, args: unknown) {
    let g = this.gesture;
    if (g === null || g.key !== key) {
      if (g !== null) this.end(g);
      g = { key, made: false, queued: null };
      this.gesture = g;
    }
    const sending = g.queued !== null;
    g.queued = { command, args };
    if (sending) return; // the queued call picks up the newest value
    const gesture = g;
    this.then(async () => {
      const q = gesture.queued;
      gesture.queued = null;
      if (q === null) return;
      await this.core.execute(q.command, q.args, gesture.key);
      gesture.made = true;
    });
  }

  private commit(key: string, command: string, args: unknown) {
    const g = this.take(key);
    if (g === null) {
      this.then(() => this.core.execute(command, args));
      return;
    }
    this.then(() => this.core.execute(command, args, key));
    this.then(() => this.core.seal());
  }

  private cancel(key: string) {
    const g = this.take(key);
    if (g === null) return;
    this.then(async () => {
      if (g.made) await this.core.undo();
      else await this.core.seal();
    });
  }

  /** The open gesture on `key`, now finished: its queued preview is dropped. */
  private take(key: string): Gesture | null {
    const g = this.gesture;
    if (g === null || g.key !== key) return null;
    this.gesture = null;
    g.queued = null;
    return g;
  }

  /** A gesture left open (a preview of something else came first): keep what it did. */
  private end(g: Gesture) {
    g.queued = null;
    this.then(() => this.core.seal());
  }

  private then(work: () => Promise<unknown>) {
    this.chain = this.chain.then(async () => {
      try {
        await work();
      } catch (e) {
        this.report(e);
      }
    });
  }
}
