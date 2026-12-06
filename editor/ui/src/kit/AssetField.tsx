// A reference to another asset, by GUID: shows the asset's name (its folder dimmed), and a
// click opens a searchable list of the assets of that kind. A pasted GUID is accepted too; a
// GUID no asset has shows as missing. The arrow button opens the asset it points at.

import { type KeyboardEvent, useRef, useState } from "react";
import { type AssetChoice, asGuid, assetLabel, filterAssets, resolveAsset } from "./assets.ts";
import type { OnEdit } from "./edit.ts";
import { IconButton } from "./layout.tsx";

export interface AssetFieldProps {
  /** The GUID held ("" or the nil GUID: none). */
  value: string;
  /** The asset kind (`mesh`, `scene`, ...), for the list's wording. */
  kind: string;
  /** The assets of that kind; `null` while loading. */
  choices: readonly AssetChoice[] | null;
  onEdit: OnEdit<string>;
  /** Opens the asset a choice names; no button without it. */
  onOpen?: (choice: AssetChoice) => void;
  /** Called when the list opens (to refresh it). */
  onBrowse?: () => void;
  readOnly?: boolean;
  /** `data-fe-id`; the list's parts get `${id}:search`, `${id}:choice:${name}`, `${id}:open`. */
  id?: string;
  /** The selection holds different assets: shown as mixed, with no open button. */
  mixed?: boolean;
}

export function AssetField({ value, kind, choices, onEdit, onOpen, onBrowse, readOnly, id, mixed }: AssetFieldProps) {
  const [open, setOpen] = useState(false);
  const [needle, setNeedle] = useState("");
  const [active, setActive] = useState(0);
  const button = useRef<HTMLButtonElement>(null);
  const resolved = resolveAsset(value, choices);
  const shown = filterAssets(choices ?? [], needle);
  const pasted = asGuid(needle);

  const close = (refocus: boolean) => {
    setOpen(false);
    setNeedle("");
    if (refocus) button.current?.focus();
  };
  const pick = (guid: string) => {
    close(true);
    if (guid.toLowerCase() !== value.toLowerCase()) onEdit(guid, "commit");
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      close(true);
    } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const step = e.key === "ArrowDown" ? 1 : -1;
      setActive((a) => Math.max(0, Math.min(shown.length - 1, a + step)));
    } else if (e.key === "Enter") {
      e.preventDefault();
      const choice = shown[active];
      if (pasted !== null) pick(pasted);
      else if (choice !== undefined) pick(choice.guid);
    }
  };

  return (
    <div
      className="fe-asset"
      onBlur={(e) => {
        if (open && !e.currentTarget.contains(e.relatedTarget as Node | null)) close(false);
      }}
    >
      <button
        ref={button}
        type="button"
        className={`fe-asset-value ${resolved.kind}`}
        disabled={readOnly}
        aria-haspopup="listbox"
        aria-expanded={open}
        data-fe-id={id}
        title={resolved.kind === "asset" ? `${resolved.choice.name}\n${resolved.choice.guid}` : value}
        onClick={(e) => {
          e.stopPropagation();
          if (open) {
            close(false);
          } else {
            setOpen(true);
            setActive(0);
            onBrowse?.();
          }
        }}
      >
        {mixed ? <span className="fe-asset-text fe-asset-none">Mixed</span> : <ValueText resolved={resolved} kind={kind} />}
        <svg className="fe-asset-chevron" viewBox="0 0 10 6" width="10" height="6" aria-hidden="true">
          <path d="M1 1l4 4 4-4" fill="none" stroke="currentColor" strokeWidth="1.5" />
        </svg>
      </button>
      {onOpen !== undefined && !mixed && resolved.kind === "asset" && (
        <IconButton
          icon="open"
          label={`Open ${assetLabel(resolved.choice.name).label}`}
          id={id === undefined ? undefined : `${id}:open`}
          onClick={() => onOpen(resolved.choice)}
        />
      )}
      {open && (
        <div className="fe-asset-popup" data-fe-overlay>
          <input
            className="fe-text"
            type="search"
            autoFocus
            spellCheck={false}
            placeholder={`Search ${kind} assets, or paste a GUID`}
            value={needle}
            data-fe-id={id === undefined ? undefined : `${id}:search`}
            onChange={(e) => {
              setNeedle(e.target.value);
              setActive(0);
            }}
            onKeyDown={onKeyDown}
          />
          <ul className="fe-asset-list" role="listbox" aria-label={`${kind} assets`}>
            {pasted !== null && (
              <li>
                <button type="button" className="fe-asset-choice active" onClick={() => pick(pasted)}>
                  <span className="fe-asset-name mono">Use {pasted}</span>
                </button>
              </li>
            )}
            {pasted === null && choices === null && <li className="fe-asset-empty">Listing...</li>}
            {pasted === null && choices !== null && shown.length === 0 && (
              <li className="fe-asset-empty">{needle === "" ? `No ${kind} assets` : "Nothing matches"}</li>
            )}
            {pasted === null &&
              shown.map((c, i) => {
                const { label, folder } = assetLabel(c.name);
                const current = c.guid.toLowerCase() === value.toLowerCase();
                return (
                  <li key={c.guid}>
                    <button
                      type="button"
                      role="option"
                      aria-selected={current}
                      className={i === active ? "fe-asset-choice active" : "fe-asset-choice"}
                      title={`${c.name}\n${c.guid}`}
                      data-fe-id={id === undefined ? undefined : `${id}:choice:${c.name}`}
                      onMouseEnter={() => setActive(i)}
                      onClick={() => pick(c.guid)}
                    >
                      <span className="fe-asset-name">{label}</span>
                      {folder !== "" && <span className="fe-asset-folder">{folder}</span>}
                    </button>
                  </li>
                );
              })}
          </ul>
        </div>
      )}
    </div>
  );
}

function ValueText({ resolved, kind }: { resolved: ReturnType<typeof resolveAsset>; kind: string }) {
  switch (resolved.kind) {
    case "asset": {
      const { label, folder } = assetLabel(resolved.choice.name);
      return (
        <span className="fe-asset-text">
          <span className="fe-asset-name">{label}</span>
          {folder !== "" && <span className="fe-asset-folder">{folder}</span>}
        </span>
      );
    }
    case "none":
      return <span className="fe-asset-text fe-asset-none">No {kind}</span>;
    case "missing":
      return <span className="fe-asset-text">Missing {kind} {resolved.guid.slice(0, 8)}</span>;
    case "unknown":
      return <span className="fe-asset-text mono">{resolved.guid}</span>;
  }
}
