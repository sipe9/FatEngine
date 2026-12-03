// A document as a tree of its JSON: the fallback for documents the schema does not describe.
// Leaves edit in place: each committed value is one `doc.set` command, so one undo step, and
// the core checks it against the cooker's rules. Clicking a row selects it in the core.

import { type KeyboardEvent, useRef, useState } from "react";
import type { DocumentState, Item, JsonValue } from "../../schema/ipc";
import { useClient } from "./editor.ts";
import { childPointer } from "./text.ts";

interface Props {
  document: DocumentState;
  selection: readonly Item[];
  attempt: <T>(work: () => Promise<T>) => Promise<T | undefined>;
}

/** Children shown under one container before the rest are summarized. */
const MAX_CHILDREN = 500;

interface Row {
  path: string;
  key: string;
  index: boolean;
  value: JsonValue;
  depth: number;
}

type Container = JsonValue[] | { [key: string]: JsonValue };

function isContainer(value: JsonValue): value is Container {
  return typeof value === "object" && value !== null;
}

function entries(value: Container): [string, JsonValue][] {
  return Array.isArray(value) ? value.map((v, i) => [String(i), v]) : Object.entries(value);
}

/** The top two levels start expanded. */
function initialExpansion(root: JsonValue): Set<string> {
  const open = new Set([""]);
  if (isContainer(root)) {
    for (const [key, value] of entries(root)) {
      if (isContainer(value)) open.add(childPointer("", key));
    }
  }
  return open;
}

function rows(value: JsonValue, path: string, depth: number, expanded: Set<string>, out: (Row | string)[]) {
  if (!isContainer(value) || !expanded.has(path)) return;
  const all = entries(value);
  for (const [key, child] of all.slice(0, MAX_CHILDREN)) {
    const childPath = childPointer(path, key);
    out.push({ path: childPath, key, index: Array.isArray(value), value: child, depth });
    rows(child, childPath, depth + 1, expanded, out);
  }
  if (all.length > MAX_CHILDREN) {
    out.push(`${all.length - MAX_CHILDREN} more`);
  }
}

export function JsonTree({ document, selection, attempt }: Props) {
  const client = useClient();
  const [expanded, setExpanded] = useState(() => initialExpansion(document.root));
  const list: (Row | string)[] = [];
  rows(document.root, "", 0, expanded, list);
  const selected = new Set(selection.filter((s) => s.doc === document.doc).map((s) => s.path));

  const toggle = (path: string) =>
    setExpanded((old) => {
      const next = new Set(old);
      if (!next.delete(path)) next.add(path);
      return next;
    });
  const select = (path: string) =>
    void attempt(() => client.execute("selection.set", { items: [{ doc: document.doc, path }] }));
  const set = (path: string, value: JsonValue) =>
    attempt(() => client.execute("doc.set", { doc: document.doc, path, value }));

  return (
    <div className="inspector" role="tree" aria-label={document.file} data-fe-id="inspector">
      {list.map((row, i) =>
        typeof row === "string" ? (
          <div key={`more-${i}`} className="row dim">
            {row}
          </div>
        ) : (
          <div
            key={row.path}
            className={selected.has(row.path) ? "row selected" : "row"}
            role="treeitem"
            aria-selected={selected.has(row.path)}
            aria-expanded={isContainer(row.value) ? expanded.has(row.path) : undefined}
            data-fe-id={`row:${row.path}`}
            style={{ paddingLeft: 8 + row.depth * 16 }}
            onClick={() => select(row.path)}
          >
            {isContainer(row.value) ? (
              <button
                type="button"
                className="toggle"
                aria-label={expanded.has(row.path) ? "Collapse" : "Expand"}
                data-fe-id={`toggle:${row.path}`}
                onClick={(e) => {
                  e.stopPropagation();
                  toggle(row.path);
                }}
              >
                {expanded.has(row.path) ? "▾" : "▸"}
              </button>
            ) : (
              <span className="toggle" />
            )}
            <span className={row.index ? "key index" : "key"}>{row.key}</span>
            <Value path={row.path} value={row.value} onSet={set} />
          </div>
        ),
      )}
    </div>
  );
}

function Value({
  path,
  value,
  onSet,
}: {
  path: string;
  value: JsonValue;
  onSet: (path: string, value: JsonValue) => Promise<unknown>;
}) {
  if (Array.isArray(value)) {
    return <span className="summary">{value.length === 1 ? "1 item" : `${value.length} items`}</span>;
  }
  if (isContainer(value)) {
    const n = Object.keys(value).length;
    return <span className="summary">{n === 1 ? "1 field" : `${n} fields`}</span>;
  }
  if (value === null) {
    return <span className="summary">null</span>;
  }
  if (typeof value === "boolean") {
    return (
      <input
        type="checkbox"
        className="check"
        checked={value}
        data-fe-id={`value:${path}`}
        onClick={(e) => e.stopPropagation()}
        onChange={(e) => void onSet(path, e.target.checked)}
      />
    );
  }
  return <TextValue path={path} value={value} onSet={onSet} />;
}

/** A number or string: typed into a draft, committed on Enter or when focus leaves (Escape
 * drops it). */
function TextValue({
  path,
  value,
  onSet,
}: {
  path: string;
  value: number | string;
  onSet: (path: string, value: JsonValue) => Promise<unknown>;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const cancelled = useRef(false);
  const number = typeof value === "number";

  const commit = async () => {
    if (cancelled.current || draft === null) {
      cancelled.current = false;
      setDraft(null);
      return;
    }
    const next = number ? Number(draft.trim()) : draft;
    if (draft.trim() !== "" || !number) {
      if (next !== value && !(number && Number.isNaN(next))) {
        await onSet(path, next);
      }
    }
    setDraft(null);
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    // Both leave the field; leaving commits, unless it was Escape.
    if (e.key === "Enter") {
      e.currentTarget.blur();
    } else if (e.key === "Escape") {
      cancelled.current = true;
      e.currentTarget.blur();
    }
  };
  return (
    <input
      className={number ? "value number" : "value"}
      type="text"
      inputMode={number ? "decimal" : "text"}
      spellCheck={false}
      value={draft ?? String(value)}
      aria-invalid={number && draft !== null && draft.trim() !== "" && Number.isNaN(Number(draft.trim()))}
      data-fe-id={`value:${path}`}
      onClick={(e) => e.stopPropagation()}
      onChange={(e) => setDraft(e.target.value)}
      onKeyDown={onKeyDown}
      onBlur={() => void commit()}
    />
  );
}
