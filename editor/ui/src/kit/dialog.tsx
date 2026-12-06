// Dialogs: a question in the page (not the system's box), asked with `ask` from anywhere and
// shown by the one DialogHost the app mounts. The page behind is dimmed and takes no input; the
// backdrop is marked `data-fe-overlay` so viewports under it do not either. Escape answers the
// cancel value, Enter the primary button. A dangerous choice is red, and the dialog focuses the
// safe button first when it has one.

import { type ReactNode, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

export interface DialogButton<T> {
  label: string;
  value: T;
  /** primary: the expected answer (Enter); danger: loses something. */
  kind?: "primary" | "danger";
  /** `data-fe-id` suffix: `dialog:${id}`. */
  id: string;
}

export interface DialogRequest<T> {
  title: string;
  body: ReactNode;
  /** In order, left to right; the last is usually the main answer. */
  buttons: DialogButton<T>[];
  /** The answer to Escape. */
  cancel: T;
}

interface Pending {
  request: DialogRequest<unknown>;
  resolve: (value: unknown) => void;
}

const queue: Pending[] = [];
let wake: (() => void) | null = null;

/** Asks a question; resolves with the button's value (the cancel value on Escape). Questions
 *  asked while one shows wait their turn. */
export function ask<T>(request: DialogRequest<T>): Promise<T> {
  return new Promise<T>((resolve) => {
    queue.push({ request: request as DialogRequest<unknown>, resolve: resolve as (value: unknown) => void });
    wake?.();
  });
}

/** Asks to confirm something that cannot be taken back: Cancel, and a red button. */
export function confirmDanger(title: string, body: ReactNode, action: string): Promise<boolean> {
  return ask({
    title,
    body,
    buttons: [
      { label: "Cancel", value: false, id: "cancel" },
      { label: action, value: true, kind: "danger", id: "confirm" },
    ],
    cancel: false,
  });
}

/** Shows the questions `ask` queues, one at a time. Mount once. */
export function DialogHost() {
  const [, setTick] = useState(0);
  useEffect(() => {
    wake = () => setTick((t) => t + 1);
    return () => {
      wake = null;
    };
  }, []);
  const head = queue[0];
  if (head === undefined) return null;
  const answer = (value: unknown) => {
    queue.shift();
    head.resolve(value);
    setTick((t) => t + 1);
  };
  return createPortal(<Dialog key={queue.length + head.request.title} request={head.request} onAnswer={answer} />, document.body);
}

function Dialog({ request, onAnswer }: { request: DialogRequest<unknown>; onAnswer: (value: unknown) => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const { title, body, buttons, cancel } = request;
  const primary = buttons.find((b) => b.kind === "primary");
  const hasDanger = buttons.some((b) => b.kind === "danger");
  // The safe button first when something could be lost, else the expected answer.
  const first = hasDanger ? buttons.find((b) => b.kind !== "danger") : (primary ?? buttons.at(-1));
  useEffect(() => {
    const target = ref.current?.querySelector<HTMLButtonElement>(`[data-fe-id="dialog:${first?.id ?? ""}"]`);
    (target ?? ref.current)?.focus();
  }, [first?.id]);

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") {
      onAnswer(cancel);
    } else if (e.key === "Enter" && primary !== undefined && !(e.target instanceof HTMLButtonElement)) {
      onAnswer(primary.value);
    } else if (e.key === "Tab") {
      // Focus stays in the dialog.
      const items = [...(ref.current?.querySelectorAll<HTMLElement>("button, input, [tabindex='0']") ?? [])];
      const at = items.indexOf(document.activeElement as HTMLElement);
      const next = items[(at + (e.shiftKey ? items.length - 1 : 1)) % items.length];
      next?.focus();
    } else {
      return;
    }
    e.preventDefault();
    e.stopPropagation();
  };

  return (
    <div className="fe-dialog-backdrop" data-fe-overlay="" onContextMenu={(e) => e.preventDefault()}>
      <div
        ref={ref}
        className="fe-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="fe-dialog-title"
        tabIndex={-1}
        data-fe-id="dialog"
        onKeyDown={onKeyDown}
      >
        <div className="fe-dialog-title" id="fe-dialog-title">
          {title}
        </div>
        <div className="fe-dialog-body">{body}</div>
        <div className="fe-dialog-buttons">
          {buttons.map((b) => (
            <button
              key={b.id}
              type="button"
              className={["fe-button", b.kind ?? ""].filter(Boolean).join(" ")}
              data-fe-id={`dialog:${b.id}`}
              onClick={() => onAnswer(b.value)}
            >
              {b.label}
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}
