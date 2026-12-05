// The menu bar: File, Edit, Select, Window, Help. A click opens a menu; while one is open,
// moving over another title opens that one, and Left/Right step between them. The entries
// come from the app (App.tsx), which owns the commands.

import { useRef, useState } from "react";
import { below, Menu, type MenuEntry } from "./kit/index.ts";

export interface MenuBarMenu {
  /** `data-fe-id`s: the title is `menubar:${id}`, its entries `menu:${id}:${entry}`. */
  id: string;
  label: string;
  entries: MenuEntry[];
}

export function MenuBar({ menus }: { menus: MenuBarMenu[] }) {
  const [open, setOpen] = useState<number | null>(null);
  const bar = useRef<HTMLDivElement>(null);
  const titles = useRef<(HTMLButtonElement | null)[]>([]);
  const shown = open === null ? undefined : menus[open];
  const title = open === null ? null : titles.current[open];
  return (
    <div className="menubar" role="menubar" ref={bar}>
      {menus.map((m, i) => (
        <button
          key={m.id}
          ref={(el) => {
            titles.current[i] = el;
          }}
          type="button"
          role="menuitem"
          className={open === i ? "menubar-title open" : "menubar-title"}
          aria-haspopup="menu"
          aria-expanded={open === i}
          data-fe-id={`menubar:${m.id}`}
          onClick={() => setOpen(open === i ? null : i)}
          onMouseEnter={() => {
            if (open !== null && open !== i) setOpen(i);
          }}
        >
          {m.label}
        </button>
      ))}
      {shown !== undefined && open !== null && title != null && (
        <Menu
          key={shown.id}
          entries={shown.entries}
          at={below(title)}
          id={`menu:${shown.id}`}
          ignore={bar.current}
          onClose={() => setOpen(null)}
          onSide={(step) => setOpen((open + step + menus.length) % menus.length)}
        />
      )}
    </div>
  );
}
