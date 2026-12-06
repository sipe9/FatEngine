// Menus: commands that pop up from a button (MenuButton, the menu bar) or at the cursor (a
// context menu, useContextMenu). Entries are items (with a shortcut shown, disabled or
// dangerous), checkboxes that keep the menu open (filters), submenus, headings and separators.
//
// A menu renders in a portal over everything, marked `data-fe-overlay` so the host gives the
// mouse to the page there even over a viewport. Keyboard: Up/Down move, Right opens a submenu,
// Left goes back, Enter or Space chooses, Escape closes. A press outside closes the menu.

import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

export type MenuEntry =
  | {
      kind: "item";
      id: string;
      label: string;
      /** Shown on the right, as typed: "Ctrl+S". */
      shortcut?: string;
      disabled?: boolean;
      /** Destroys something (Delete): drawn in the error colour. */
      danger?: boolean;
      /** One of a set of choices (a view mode): `true` marks the current one with a tick. */
      checked?: boolean;
      onSelect: () => void;
    }
  | { kind: "check"; id: string; label: string; checked: boolean; onToggle: (checked: boolean) => void }
  | { kind: "submenu"; id: string; label: string; disabled?: boolean; entries: MenuEntry[] }
  | { kind: "heading"; label: string }
  | { kind: "separator" };

/** Where a menu opens: its top left at `x`, `y`; when it does not fit to the right, its right
 *  edge at `flipX` (a submenu beside its parent, or the window's edge). */
export interface MenuPlace {
  x: number;
  y: number;
  flipX?: number;
}

/** Below an element (a button), left aligned. */
export function below(element: Element): MenuPlace {
  const r = element.getBoundingClientRect();
  return { x: r.left, y: r.bottom + 2 };
}

const MARGIN = 4;

function chooseable(e: MenuEntry): boolean {
  return (e.kind === "item" || e.kind === "submenu") ? !e.disabled : e.kind === "check";
}

export interface MenuProps {
  entries: MenuEntry[];
  at: MenuPlace;
  /** Closes the whole menu (after a choice, Escape, a press outside). */
  onClose: () => void;
  /** `data-fe-id` prefix: entries are `${id}:${entry.id}`. */
  id: string;
  /** A press here does not count as outside (the button that opened it toggles instead). */
  ignore?: Element | null;
  /** Focus the menu when it opens (keyboard use); a menu opened by the mouse takes it too. */
  autoFocus?: boolean;
  /** For a submenu: goes back to the parent (Left). */
  onBack?: () => void;
  /** Left/Right on a menu without a submenu there: the menu bar moves to its neighbour. */
  onSide?: (step: -1 | 1) => void;
}

export function Menu({ entries, at, onClose, id, ignore, autoFocus = true, onBack, onSide }: MenuProps) {
  const ref = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState<{ x: number; y: number } | null>(null);
  const [active, setActive] = useState(-1);
  // The submenu open, by entry index, and whether the keyboard opened it (it takes focus).
  const [sub, setSub] = useState<{ index: number; keys: boolean } | null>(null);
  const itemRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const nested = onBack !== undefined;

  useLayoutEffect(() => {
    const el = ref.current;
    if (el === null) return;
    const { width, height } = el.getBoundingClientRect();
    let x = at.x;
    if (x + width > window.innerWidth - MARGIN) x = (at.flipX ?? window.innerWidth - MARGIN) - width;
    const y = Math.min(at.y, window.innerHeight - MARGIN - height);
    setPlace({ x: Math.max(MARGIN, x), y: Math.max(MARGIN, y) });
  }, [at.x, at.y, at.flipX]);

  useEffect(() => {
    if (autoFocus) ref.current?.focus({ preventScroll: true });
  }, [autoFocus]);

  // The root menu closes on a press outside every menu, a resize or the window losing focus.
  useEffect(() => {
    if (nested) return;
    const onDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (target instanceof Element && target.closest("[data-fe-menu]") !== null) return;
      if (ignore != null && target !== null && ignore.contains(target)) return;
      onClose();
    };
    const close = () => onClose();
    document.addEventListener("pointerdown", onDown, true);
    window.addEventListener("resize", close);
    window.addEventListener("blur", close);
    return () => {
      document.removeEventListener("pointerdown", onDown, true);
      window.removeEventListener("resize", close);
      window.removeEventListener("blur", close);
    };
  }, [nested, ignore, onClose]);

  const choose = (index: number, keys: boolean) => {
    const e = entries[index];
    if (e === undefined || !chooseable(e)) return;
    if (e.kind === "item") {
      onClose();
      e.onSelect();
    } else if (e.kind === "check") {
      e.onToggle(!e.checked);
    } else if (e.kind === "submenu") {
      setSub({ index, keys });
    }
  };

  const move = (step: 1 | -1) => {
    const n = entries.length;
    for (let k = 1; k <= n; k++) {
      const i = (((active < 0 && step < 0 ? 0 : active) + step * k) % n + n) % n;
      const e = entries[i];
      if (e !== undefined && chooseable(e)) {
        setActive(i);
        itemRefs.current[i]?.focus({ preventScroll: true });
        return;
      }
    }
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (sub?.keys) return; // the submenu has the keys
    const current = entries[active];
    switch (e.key) {
      case "ArrowDown":
        move(1);
        break;
      case "ArrowUp":
        move(-1);
        break;
      case "ArrowRight":
        if (current?.kind === "submenu" && !current.disabled) setSub({ index: active, keys: true });
        else onSide?.(1);
        break;
      case "ArrowLeft":
        if (onBack !== undefined) onBack();
        else onSide?.(-1);
        break;
      case "Enter":
      case " ":
        if (active >= 0) choose(active, true);
        break;
      case "Escape":
        onClose();
        break;
      default:
        return;
    }
    e.preventDefault();
    e.stopPropagation();
  };

  const hasChecks = entries.some((x) => x.kind === "check" || (x.kind === "item" && x.checked !== undefined));
  const open = sub === null ? undefined : entries[sub.index];
  const subButton = sub === null ? null : itemRefs.current[sub.index];

  const menu = (
    <div
      ref={ref}
      className="fe-menu"
      role="menu"
      tabIndex={-1}
      data-fe-menu=""
      data-fe-overlay=""
      data-fe-id={id}
      style={place === null ? { left: at.x, top: at.y, visibility: "hidden" } : { left: place.x, top: place.y }}
      onKeyDown={onKeyDown}
      onContextMenu={(e) => e.preventDefault()}
    >
      {entries.map((entry, i) => {
        if (entry.kind === "separator") return <div key={`sep${i}`} className="fe-menu-separator" role="separator" />;
        if (entry.kind === "heading") {
          return (
            <div key={`head${i}`} className="fe-menu-heading">
              {entry.label}
            </div>
          );
        }
        const disabled = entry.kind !== "check" && entry.disabled === true;
        const classes = [
          "fe-menu-item",
          i === active || sub?.index === i ? "active" : "",
          entry.kind === "item" && entry.danger ? "danger" : "",
        ];
        return (
          <button
            key={entry.id}
            ref={(el) => {
              itemRefs.current[i] = el;
            }}
            type="button"
            role={entry.kind === "check" ? "menuitemcheckbox" : entry.kind === "item" && entry.checked !== undefined ? "menuitemradio" : "menuitem"}
            aria-checked={entry.kind === "check" || entry.kind === "item" ? entry.checked : undefined}
            aria-haspopup={entry.kind === "submenu" ? "menu" : undefined}
            aria-expanded={entry.kind === "submenu" ? sub?.index === i : undefined}
            className={classes.filter(Boolean).join(" ")}
            disabled={disabled}
            tabIndex={-1}
            data-fe-id={`${id}:${entry.id}`}
            onMouseEnter={() => {
              setActive(disabled ? -1 : i);
              if (entry.kind === "submenu" && !disabled) setSub({ index: i, keys: false });
              else if (sub !== null) setSub(null);
            }}
            onClick={() => choose(i, false)}
          >
            {hasChecks && (
              <span className="fe-menu-check">
                {entry.kind === "check" && <CheckBox on={entry.checked} />}
                {entry.kind === "item" && entry.checked === true && <Tick />}
              </span>
            )}
            <span className="fe-menu-label">{entry.label}</span>
            {entry.kind === "item" && entry.shortcut !== undefined && <span className="fe-menu-shortcut">{entry.shortcut}</span>}
            {entry.kind === "submenu" && (
              <svg className="fe-menu-arrow" viewBox="0 0 16 16" width="10" height="10" aria-hidden="true">
                <path d="M6 3.5l4.5 4.5L6 12.5" fill="none" stroke="currentColor" strokeWidth="1.6" />
              </svg>
            )}
          </button>
        );
      })}
    </div>
  );

  return (
    <>
      {createPortal(menu, document.body)}
      {open?.kind === "submenu" && subButton != null && (
        <Menu
          key={sub?.index}
          entries={open.entries}
          at={subAt(subButton, ref.current)}
          onClose={onClose}
          id={`${id}:${open.id}`}
          autoFocus={sub?.keys === true}
          onBack={() => {
            const index = sub?.index ?? -1;
            setSub(null);
            itemRefs.current[index]?.focus({ preventScroll: true });
            ref.current?.focus({ preventScroll: true });
          }}
        />
      )}
    </>
  );
}

/** A submenu beside its parent's item: to the right, else to the left. */
function subAt(item: Element, parent: Element | null): MenuPlace {
  const r = item.getBoundingClientRect();
  const p = parent?.getBoundingClientRect() ?? r;
  return { x: p.right - 2, y: r.top - 5, flipX: p.left + 2 };
}

/** The current choice's mark: a tick in the accent colour, no box. */
function Tick() {
  return (
    <svg className="fe-menu-tick" viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
      <path d="M3.5 8.5l3 3 6-7" fill="none" stroke="currentColor" strokeWidth="2" />
    </svg>
  );
}

function CheckBox({ on }: { on: boolean }) {
  return (
    <span className={on ? "fe-menu-box on" : "fe-menu-box"} aria-hidden="true">
      {on && (
        <svg viewBox="0 0 16 16" width="11" height="11">
          <path d="M3.5 8.5l3 3 6-7" fill="none" stroke="currentColor" strokeWidth="2" />
        </svg>
      )}
    </span>
  );
}

export interface MenuButtonProps {
  label: ReactNode;
  entries: MenuEntry[];
  id: string;
  title?: string;
  /** Quiet: no border until hovered (toolbars). */
  quiet?: boolean;
}

/** A button that opens a menu below itself (Add, Filter). */
export function MenuButton({ label, entries, id, title, quiet }: MenuButtonProps) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLButtonElement>(null);
  return (
    <>
      <button
        ref={ref}
        type="button"
        className={["fe-button", "fe-menu-button", quiet ? "quiet" : "", open ? "open" : ""].filter(Boolean).join(" ")}
        aria-haspopup="menu"
        aria-expanded={open}
        title={title}
        data-fe-id={id}
        onClick={() => setOpen((o) => !o)}
      >
        {label}
        <svg viewBox="0 0 16 16" width="8" height="8" aria-hidden="true">
          <path d="M3 5.5h10L8 11z" fill="currentColor" />
        </svg>
      </button>
      {open && ref.current !== null && (
        <Menu entries={entries} at={below(ref.current)} onClose={() => setOpen(false)} id={`${id}:menu`} ignore={ref.current} />
      )}
    </>
  );
}

/** A context menu: `open` from an `onContextMenu` handler with the entries for what was
 *  clicked; render `menu` anywhere. */
export function useContextMenu(id: string): {
  open: (e: React.MouseEvent, entries: MenuEntry[]) => void;
  menu: ReactNode;
} {
  const [state, setState] = useState<{ x: number; y: number; entries: MenuEntry[] } | null>(null);
  return {
    open: (e, entries) => {
      e.preventDefault();
      e.stopPropagation();
      if (entries.length > 0) setState({ x: e.clientX, y: e.clientY, entries });
    },
    menu: state === null ? null : <Menu id={id} entries={state.entries} at={{ x: state.x, y: state.y }} onClose={() => setState(null)} />,
  };
}
