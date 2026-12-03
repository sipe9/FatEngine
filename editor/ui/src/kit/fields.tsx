// The small controls: a checkbox, a text field and a choice of named values.

import { type KeyboardEvent, useRef, useState } from "react";
import type { Mixed, OnEdit } from "./edit.ts";

export interface CheckboxProps extends Mixed {
  value: boolean;
  onEdit: OnEdit<boolean>;
  readOnly?: boolean;
  id?: string;
  label?: string;
}

/** A drawn checkbox (Space toggles it), with an optional label after it. */
export function Checkbox({ value, onEdit, readOnly, id, label, mixed }: CheckboxProps) {
  const state = mixed ? "mixed" : value;
  return (
    <button
      type="button"
      role="checkbox"
      className="fe-checkbox"
      aria-checked={state}
      aria-readonly={readOnly}
      disabled={readOnly}
      data-fe-id={id}
      onClick={(e) => {
        e.stopPropagation();
        onEdit(mixed ? true : !value, "commit");
      }}
    >
      <span className="fe-checkbox-box" aria-hidden="true">
        {state === true && (
          <svg viewBox="0 0 12 12" width="12" height="12">
            <path d="M2.5 6.5 5 9l4.5-6" fill="none" stroke="currentColor" strokeWidth="2" />
          </svg>
        )}
        {state === "mixed" && <span className="fe-checkbox-dash" />}
      </span>
      {label && <span className="fe-checkbox-label">{label}</span>}
    </button>
  );
}

export interface TextFieldProps extends Mixed {
  value: string;
  onEdit: OnEdit<string>;
  readOnly?: boolean;
  /** Values, paths and ids read best in the mono face. */
  mono?: boolean;
  placeholder?: string;
  id?: string;
  title?: string;
}

/** Text typed into a draft and committed on Enter or when focus leaves; Escape drops it. */
export function TextField({ value, onEdit, readOnly, mono, placeholder, id, title, mixed }: TextFieldProps) {
  const [draft, setDraft] = useState<string | null>(null);
  const cancelled = useRef(false);
  const commit = () => {
    const text = draft;
    setDraft(null);
    if (cancelled.current || text === null) {
      cancelled.current = false;
      return;
    }
    if (text !== value || mixed) onEdit(text, "commit");
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") e.currentTarget.blur();
    if (e.key === "Escape") {
      cancelled.current = true;
      e.currentTarget.blur();
    }
  };
  return (
    <input
      type="text"
      className={mono ? "fe-text mono" : "fe-text"}
      spellCheck={false}
      value={draft ?? (mixed ? "" : value)}
      placeholder={mixed ? "Mixed" : placeholder}
      readOnly={readOnly}
      title={title ?? (readOnly ? value : undefined)}
      data-fe-id={id}
      onChange={(e) => setDraft(e.target.value)}
      onKeyDown={onKeyDown}
      onBlur={commit}
    />
  );
}

export interface EnumOption {
  value: string;
  label?: string;
  doc?: string;
}

export interface EnumFieldProps extends Mixed {
  value: string;
  options: readonly EnumOption[];
  onEdit: OnEdit<string>;
  readOnly?: boolean;
  id?: string;
}

/** One of a set of named values. */
export function EnumField({ value, options, onEdit, readOnly, id, mixed }: EnumFieldProps) {
  const known = options.some((o) => o.value === value);
  return (
    <div className="fe-select">
      <select
        value={mixed ? "" : value}
        disabled={readOnly}
        data-fe-id={id}
        onChange={(e) => onEdit(e.target.value, "commit")}
      >
        {mixed && <option value="">Mixed</option>}
        {!known && !mixed && <option value={value}>{value}</option>}
        {options.map((o) => (
          <option key={o.value} value={o.value} title={o.doc}>
            {o.label ?? o.value}
          </option>
        ))}
      </select>
      <svg className="fe-select-chevron" viewBox="0 0 10 6" width="10" height="6" aria-hidden="true">
        <path d="M1 1l4 4 4-4" fill="none" stroke="currentColor" strokeWidth="1.5" />
      </svg>
    </div>
  );
}
