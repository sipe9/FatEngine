// Structure shared by every panel: property rows, collapsible sections, panels with a header,
// and buttons.

import { type ButtonHTMLAttributes, type MouseEvent, type ReactNode, useState } from "react";
import { type Glyph, Icon } from "./icons.tsx";

export interface PropertyRowProps {
  label: string;
  /** The property's documentation: the label's tooltip. */
  doc?: string;
  /** When given, a reset arrow appears while `changed` is true. */
  onReset?: () => void;
  changed?: boolean;
  /** What sits in the trailing slot instead (remove, for an optional value). */
  action?: ReactNode;
  /** Depth under nested structs, for indentation. */
  depth?: number;
  selected?: boolean;
  /** A click on the row (its modifier keys say how to select). */
  onSelect?: (e: MouseEvent) => void;
  id?: string;
  children: ReactNode;
}

/** A label column, the control, and a reset slot of fixed width (so controls line up). */
export function PropertyRow(props: PropertyRowProps) {
  const { label, doc, onReset, changed, action, depth = 0, selected, onSelect, id, children } = props;
  return (
    <div
      className={selected ? "fe-row selected" : "fe-row"}
      data-fe-id={id}
      onClick={onSelect}
      style={depth > 0 ? { paddingLeft: `calc(var(--s2) + ${depth * 12}px)` } : undefined}
    >
      <span className="fe-row-label" title={doc ? `${label}: ${doc}` : label}>
        {label}
      </span>
      <div className="fe-row-control">{children}</div>
      <span className="fe-row-reset">
        {action ??
          (onReset && changed && <IconButton icon="reset" label={`Reset ${label}`} title="Reset to default" onClick={onReset} />)}
      </span>
    </div>
  );
}

/** Whether each section is open, by key: kept across tab switches and re-renders. */
const openSections = new Map<string, boolean>();

export interface SectionProps {
  title: string;
  /** Remembers open/closed under this key. */
  stateKey?: string;
  defaultOpen?: boolean;
  /** Shown dim after the title ("3 items"). */
  note?: string;
  /** Buttons on the right of the header. */
  actions?: ReactNode;
  depth?: number;
  id?: string;
  /** Shown open whatever its state (while a search filters the rows inside). */
  forceOpen?: boolean;
  /** Makes the title select (the click's modifier keys say how); the caret alone opens and
   *  closes, and a double click on the title does too. `id` stays on the caret. */
  onSelect?: (e: MouseEvent) => void;
  selected?: boolean;
  /** `data-fe-id` of the title, with `onSelect`. */
  selectId?: string;
  children: ReactNode;
}

/** A header that opens and closes its body. */
export function Section(props: SectionProps) {
  const { title, stateKey, defaultOpen = true, note, actions, depth = 0, id, forceOpen, onSelect, selected, selectId, children } = props;
  const [stateOpen, setOpenState] = useState(() => (stateKey ? openSections.get(stateKey) : undefined) ?? defaultOpen);
  const open = forceOpen === true || stateOpen;
  const setOpen = (next: boolean) => {
    if (stateKey) openSections.set(stateKey, next);
    setOpenState(next);
  };
  // A press focuses the button without scrolling: the browser's scroll-on-focus could move
  // the list under the pointer before the release (a header at the scroller's edge).
  const focusInPlace = (e: MouseEvent<HTMLButtonElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.focus({ preventScroll: true });
  };
  const caret = (
    <svg className="fe-caret" viewBox="0 0 8 8" width="8" height="8" aria-hidden="true">
      <path d={open ? "M0 2h8L4 7z" : "M2 0v8l5-4z"} fill="currentColor" />
    </svg>
  );
  const label = (
    <>
      <span className="fe-section-title">{title}</span>
      {note && <span className="fe-section-note">{note}</span>}
    </>
  );
  return (
    <section className={depth > 0 ? "fe-section nested" : "fe-section"}>
      <div
        className={selected ? "fe-section-head selected" : "fe-section-head"}
        style={depth > 0 ? { paddingLeft: `calc(var(--s2) + ${depth * 12}px)` } : undefined}
      >
        {onSelect === undefined ? (
          <button
            type="button"
            className="fe-section-toggle"
            aria-expanded={open}
            data-fe-id={id}
            onMouseDown={focusInPlace}
            onClick={() => setOpen(!open)}
          >
            {caret}
            {label}
          </button>
        ) : (
          <>
            <button
              type="button"
              className="fe-section-caret"
              aria-expanded={open}
              aria-label={open ? `Collapse ${title}` : `Expand ${title}`}
              data-fe-id={id}
              onMouseDown={focusInPlace}
              onClick={() => setOpen(!open)}
            >
              {caret}
            </button>
            <button
              type="button"
              className="fe-section-toggle"
              aria-pressed={selected === true}
              title="Click to select; Ctrl+click adds, Shift+click selects the run"
              data-fe-id={selectId}
              onMouseDown={focusInPlace}
              onClick={onSelect}
              onDoubleClick={() => setOpen(!open)}
            >
              {label}
            </button>
          </>
        )}
        {actions && <span className="fe-section-actions">{actions}</span>}
      </div>
      {open && <div className="fe-section-body">{children}</div>}
    </section>
  );
}

export interface PanelProps {
  title: string;
  actions?: ReactNode;
  className?: string;
  children: ReactNode;
}

/** A titled panel whose body scrolls. */
export function Panel({ title, actions, className, children }: PanelProps) {
  return (
    <div className={className ? `fe-panel ${className}` : "fe-panel"}>
      <div className="fe-panel-head">
        <span className="fe-panel-title">{title}</span>
        {actions && <span className="fe-panel-actions">{actions}</span>}
      </div>
      <div className="fe-panel-body">{children}</div>
    </div>
  );
}

export type ButtonVariant = "default" | "primary" | "quiet";

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  id?: string;
}

/** The one button: `primary` for the main action of a dialog, `quiet` inside dense rows. */
export function Button({ variant = "default", id, className, type = "button", ...rest }: ButtonProps) {
  const classes = ["fe-button", variant === "default" ? "" : variant, className ?? ""].filter(Boolean).join(" ");
  return <button type={type} className={classes} data-fe-id={id} {...rest} />;
}

export interface IconButtonProps {
  icon: Glyph;
  /** Read by screen readers; also the tooltip unless `title` is given. */
  label: string;
  title?: string;
  onClick: () => void;
  disabled?: boolean;
  id?: string;
}

/** A small square button with a glyph: row and header actions. Its click does not select the
 *  row it sits in. */
export function IconButton({ icon, label, title, onClick, disabled, id }: IconButtonProps) {
  return (
    <button
      type="button"
      className="fe-icon-button"
      title={title ?? label}
      aria-label={label}
      disabled={disabled}
      data-fe-id={id}
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
    >
      <Icon glyph={icon} />
    </button>
  );
}
