// A document's properties, laid out from the cooker's schema: each field gets the kit control
// `controlFor` picks for its type, structs and categories become sections, optional fields
// can be added and removed, lists and maps gain and lose entries. Every edit is a core
// command (`doc.set`, `doc.insert`, `doc.remove`), checked by the cooker's rules; a drag is one
// undo step (see edits.ts). A document with no schema root falls back to the JSON tree.
//
// List and map entries are selected from their headers (Ctrl+click adds, Shift+click selects
// the run). With two or more entries of one type selected, a Selection block at the top edits
// their shared fields together: one `doc.set_many`, one undo step (see multi.ts).

import "./inspector.css";

import { createContext, type ReactNode, useCallback, useContext, useMemo, useState } from "react";
import type { DocumentState, Item, JsonValue } from "../../../schema/ipc";
import { useClient } from "../editor.ts";
import { useWorkbench } from "../workbench.ts";
import { JsonTree } from "../JsonTree.tsx";
import {
  AssetField,
  Checkbox,
  ColorField,
  DirectionField,
  type EditPhase,
  EnumField,
  IconButton,
  NumberField,
  type OnVectorEdit,
  PropertyRow,
  RotationField,
  Section,
  SliderField,
  TextField,
  VectorField,
} from "../kit/index.ts";
import { childPointer } from "../text.ts";
import {
  assetChoices,
  type Control,
  controlFor,
  defaultFor,
  fieldControl,
  fieldDefault,
  fieldWords,
  type FirstAsset,
  groupFields,
  type Json,
  labelOf,
  matchesSearch,
  sameJson,
  unwrapOption,
  variantDefault,
} from "./controls.ts";
import { Edits } from "./edits.ts";
import {
  groupOf,
  type Merged,
  merge,
  mergeDegrees,
  modeOf,
  nextSelection,
  type SelectMode,
  type SetEdit,
  setAxisOnAll,
  setDegreeOnAll,
  setOnAll,
  typeAt,
  valueAt,
} from "./multi.ts";
import type { Focus } from "../outliner/outline.ts";
import { quaternionFromDegrees } from "../kit/rotation.ts";
import { type FieldDef, lookup, rootOf, type Schema, type SchemaType, type StructDef } from "./schema.ts";
import { schema } from "./schemaData.ts";
import { layersOf } from "./stack.ts";
import { StackPanel } from "./StackPanel.tsx";

/** What the inspector shows of its document: a part an Outliner row chose (all of it by
 *  default), or the document's selection (one entry's fields; for several, the block that
 *  edits them together). */
export type Scope = Focus | { kind: "selection" };

interface Props {
  document: DocumentState;
  selection: readonly Item[];
  attempt: <T>(work: () => Promise<T>) => Promise<T | undefined>;
  scope?: Scope;
}

/** Entries shown in one list or map before the rest are summarized. */
const MAX_ENTRIES = 500;

interface Context {
  schema: Schema;
  doc: number;
  selected: ReadonlySet<string>;
  /** Lists shown as a count and an add button, without their entries (Focus "all"). */
  summarized: ReadonlySet<string>;
  select: (path: string, mode: SelectMode) => void;
  deselect: () => void;
  /** Sets the value at `path` (adding a missing field). */
  set: (path: string, value: Json, phase?: EditPhase) => void;
  /** Several values as one step; `key` names the gesture (one per field). */
  setMany: (key: string, edits: SetEdit[], phase: EditPhase) => void;
  insert: (path: string, value: Json) => void;
  remove: (path: string) => void;
}

const Ctx = createContext<Context | null>(null);

/** The search text, lower case: rows show when they or something inside them match. Inside a
 *  property whose own label matched it is "" again, so all of it shows. */
const Search = createContext("");

function useCtx(): Context {
  const c = useContext(Ctx);
  if (c === null) throw new Error("outside a DocumentInspector");
  return c;
}

export function DocumentInspector({ document, selection, attempt, scope = { kind: "all" } }: Props) {
  const client = useClient();
  const root = rootOf(schema, document.root);
  const edits = useMemo(
    () => new Edits(client, (e) => void attempt(() => Promise.reject(e instanceof Error ? e : new Error(String(e))))),
    [client, attempt],
  );
  const [search, setSearch] = useState("");
  const doc = document.doc;
  const order = selection.filter((s) => s.doc === doc).map((s) => s.path);
  const selected = new Set(order);
  const ctx: Context = {
    schema,
    doc,
    selected,
    summarized: new Set(scope.kind === "all" ? (scope.summarized ?? []) : []),
    select: (path, mode) => {
      const items = nextSelection(order, path, mode).map((p) => ({ doc, path: p }));
      void attempt(() => client.execute("selection.set", { items }));
    },
    deselect: () => void attempt(() => client.execute("selection.clear", {})),
    set: (path, value, phase = "commit") => edits.edit(`${doc}:${path}`, "doc.set", { doc, path, value }, phase),
    setMany: (key, list, phase) => edits.edit(`${doc}:multi:${key}`, "doc.set_many", { edits: list }, phase),
    insert: (path, value) => edits.edit(`${doc}:${path}`, "doc.insert", { doc, path, value }, "commit"),
    remove: (path) => edits.edit(`${doc}:${path}`, "doc.remove", { doc, path }, "commit"),
  };
  if (root === undefined || !isObject(document.root)) {
    return <JsonTree document={document} selection={selection} attempt={attempt} />;
  }
  return (
    <Ctx value={ctx}>
      <div className="inspector-panel">
        <div className="inspector-search">
          <input
            className="fe-text"
            type="search"
            placeholder="Search properties"
            value={search}
            spellCheck={false}
            data-fe-id="inspector:search"
            onChange={(e) => setSearch(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") setSearch("");
            }}
          />
        </div>
        {(scope.kind === "all" || scope.kind === "selection") && <MultiEdit root={root} value={document.root} paths={order} />}
        <div className="inspector" aria-label={document.file} data-fe-id="inspector">
          {scope.kind === "all" && document.root.format === "fe.material" && layersOf(document.root).length > 0 && (
            <StackPanel
              doc={doc}
              root={document.root}
              setLayers={(layers) => ctx.set("/layers", layers)}
              showLayer={(i) => {
                const at = `/layers/${i}`;
                ctx.select(at, "single");
                window.document.querySelector(`[data-fe-id="select:${at}"]`)?.scrollIntoView({ block: "nearest" });
              }}
            />
          )}
          <Search value={search.trim().toLowerCase()}>
            {scope.kind === "all" ? (
              <StructFields def={root} value={document.root} path="" depth={0} />
            ) : (
              <ScopedFields root={root} value={document.root} scope={scope} order={order} />
            )}
          </Search>
        </div>
      </div>
    </Ctx>
  );
}

/** A reference to another asset: picked from the content files of its kind, opened in its own
 *  panel. */
function AssetRefField(props: {
  kind: string;
  value: string;
  readOnly: boolean;
  id: string;
  mixed?: boolean;
  onEdit: (v: Json, phase: EditPhase) => void;
}) {
  const { kind, value, readOnly, id, mixed, onEdit } = props;
  const wb = useWorkbench();
  const choices = useMemo(() => assetChoices(wb.assets, kind), [wb.assets, kind]);
  const paths = useMemo(() => new Map((wb.assets ?? []).map((f) => [f.name, f.path])), [wb.assets]);
  return (
    <AssetField
      value={value}
      kind={kind}
      choices={choices}
      readOnly={readOnly}
      id={id}
      mixed={mixed}
      onEdit={onEdit}
      onBrowse={wb.refreshFiles}
      onOpen={(choice) => {
        const path = paths.get(choice.name);
        if (path !== undefined) wb.open(path);
      }}
    />
  );
}

/** The fields several selected entries of one type share, edited together; nested values
 *  are left to each entry. Selected entries of different types are only named. It stays in
 *  view above the properties, which scroll on their own. */
function MultiEdit({ root, value, paths }: { root: StructDef; value: JsonValue; paths: readonly string[] }) {
  const ctx = useCtx();
  const live = paths.filter((p) => valueAt(value, p) !== undefined);
  const group = groupOf(ctx.schema, root, live);
  if (group === null) return null;
  const clear = (
    <IconButton
      icon="remove"
      label="Clear the selection"
      id="multi:clear"
      onClick={ctx.deselect}
    />
  );
  if (group.kind === "mixed") {
    if (group.names.includes("?")) return null;
    return (
      <div className="inspector-multi" data-fe-id="multi">
        <Section title="Selection" note={`${live.length} items`} stateKey="multi" actions={clear}>
          <div className="inspector-more">
            {group.names.join(", ")}: select entries of one type to edit them together.
          </div>
        </Section>
      </div>
    );
  }
  const objects = group.paths.map((p) => valueAt(value, p) ?? null);
  const nested: string[] = [];
  const rows = group.def.fields.flatMap((f) => {
    const control = fieldControl(ctx.schema, f);
    if (control.control === "struct" || control.control === "list" || control.control === "map" || control.control === "tuple") {
      nested.push(labelOf(f.name));
      return [];
    }
    return [<MultiField key={f.name} field={f} control={control} paths={group.paths} merged={merge(f, objects)} />];
  });
  return (
    <div className="inspector-multi" data-fe-id="multi">
      <Section title="Selection" note={`${group.paths.length} × ${group.name}`} stateKey="multi" actions={clear}>
        {rows}
        {nested.length > 0 && <div className="inspector-more">Edited per entry: {nested.join(", ")}</div>}
      </Section>
    </div>
  );
}

/** One shared field of a multi-selection. A vector axis edit sets that axis alone, so each
 *  entry keeps its other axes; a rotation does so in the degrees shown. */
function MultiField({ field, control, paths, merged }: { field: FieldDef; control: Control; paths: string[]; merged: Merged }) {
  const ctx = useCtx();
  const label = labelOf(field.name);
  const id = `multi:${field.name}`;
  const row = (body: ReactNode) => (
    <PropertyRow label={label} doc={field.doc || undefined} id={`row:${id}`}>
      {body}
    </PropertyRow>
  );
  const value = merged.value;
  if (value === undefined || value === null) return row(<span className="inspector-unset">Not set</span>);
  if (control.control === "rotation" && merged.mixed) {
    const { degrees, axes } = mergeDegrees(merged);
    return row(
      <VectorField
        value={degrees}
        unit="°"
        decimals={2}
        id={id}
        mixed={axes}
        onEdit={(next, phase, axis) =>
          ctx.setMany(
            field.name,
            axis === undefined
              ? setOnAll(ctx.doc, paths, field.name, quaternionFromDegrees(next))
              : setDegreeOnAll(ctx.doc, paths, field.name, merged, axis, next[axis] ?? 0),
            phase,
          )
        }
      />,
    );
  }
  const onEdit: LeafEdit = (v, phase, axis) => {
    const n = axis !== undefined && Array.isArray(v) ? v[axis] : undefined;
    const list =
      typeof n === "number" && axis !== undefined
        ? setAxisOnAll(ctx.doc, paths, field.name, merged, axis, n)
        : setOnAll(ctx.doc, paths, field.name, v);
    ctx.setMany(field.name, list, phase);
  };
  return row(
    <Leaf
      control={control}
      value={value}
      id={id}
      onEdit={onEdit}
      readOnly={false}
      mixed={merged}
      fallback={<span className="inspector-unset">{merged.mixed ? "Mixed" : "Unexpected value"}</span>}
    />,
  );
}

function isObject(value: unknown): value is { [key: string]: JsonValue } {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** A struct's fields: uncategorized ones as rows, then a sub-section per category. Fields the
 *  file has but the schema does not know are shown as JSON at the end. */
/** The part of the document `scope` names. */
function ScopedFields({ root, value, scope, order }: { root: StructDef; value: JsonValue; scope: Exclude<Scope, { kind: "all" }>; order: readonly string[] }) {
  const ctx = useCtx();
  if (scope.kind === "selection" && order.length !== 1) return null;
  const path = scope.kind === "selection" ? entryOf(ctx.schema, root, order[0] ?? "") : scope.path;
  const type = typeAt(ctx.schema, root, path);
  const def = type?.kind === "named" ? lookup(ctx.schema, type) : undefined;
  const at = valueAt(value as Json, path) as JsonValue | undefined;
  if (def?.kind !== "struct") return <div className="inspector-more">Nothing to show at {path}.</div>;
  if (!isObject(at)) {
    // An optional struct the document does not have yet (a map without lighting).
    const name = labelOf(path.slice(path.lastIndexOf("/") + 1)).toLowerCase();
    return (
      <div className="inspector-more">
        The map has no {name} settings yet; it uses the defaults.{" "}
        <button type="button" className="fe-button" data-fe-id={`add:${path}`} onClick={() => ctx.set(path, {})}>
          Add {name}
        </button>
      </div>
    );
  }
  return <StructFields def={def} value={at} path={path} depth={0} category={scope.kind === "category" ? scope.category : undefined} />;
}

/** The innermost list entry holding `path` that is a struct (a placement, a light), or `path`:
 *  a field clicked in an entry's Details selects the field, and the entry stays in view. */
function entryOf(schema: Schema, root: StructDef, path: string): string {
  const parts = path.split("/");
  for (let n = parts.length; n > 1; n--) {
    if (!/^\d+$/.test(parts[n - 1] ?? "")) continue;
    const prefix = parts.slice(0, n).join("/");
    const type = typeAt(schema, root, prefix);
    if (type?.kind === "named" && lookup(schema, type)?.kind === "struct") return prefix;
  }
  return path;
}

/** Types the Outliner edits (names, folders, hidden and locked), left out of Details. */
const OUTLINER_OWNED = new Set(["EditorEntitySource", "MapEditorSource"]);

function outlinerOwned(f: FieldDef): boolean {
  const t = f.type.kind === "option" ? f.type.of : f.type;
  return t.kind === "named" && OUTLINER_OWNED.has(t.name);
}

/** A struct's fields, in sections by category; with `category`, only that category's fields,
 *  without its section. */
function StructFields({ def, value, path, depth, category, tag }: { def: StructDef; value: { [key: string]: JsonValue }; path: string; depth: number; category?: string; tag?: string }) {
  const ctx = useCtx();
  const needle = useContext(Search);
  const known = new Set([...def.fields.map((f) => f.name), ...(tag === undefined ? [] : [tag])]);
  const extra = category !== undefined ? [] : Object.keys(value).filter((k) => !known.has(k) && k.toLowerCase().includes(needle));
  const grouped = groupFields(def).map((g) => ({ ...g, fields: g.fields.filter((f) => !outlinerOwned(f)) }));
  const groups = category === undefined ? grouped : grouped.filter((g) => g.category === category).map((g): { category?: string; fields: FieldDef[] } => ({ fields: g.fields }));
  return (
    <>
      {groups.map((group) => {
        // A category whose name matches shows all its fields.
        const whole = needle !== "" && group.category?.toLowerCase().includes(needle) === true;
        const shown = whole ? group.fields : group.fields.filter((f) => matchesSearch(ctx.schema, fieldWords(f), f.type, value[f.name], needle));
        if (shown.length === 0) return null;
        const rows = shown.map((f) => (
          <FieldView key={f.name} field={f} value={value[f.name]} path={childPointer(path, f.name)} depth={depth} />
        ));
        return group.category === undefined ? (
          rows
        ) : (
          <Section
            key={group.category}
            title={group.category}
            stateKey={`category:${path}/${group.category}`}
            depth={depth}
            id={`toggle:${path}#${group.category}`}
            forceOpen={needle !== ""}
          >
            {whole ? <Search value="">{rows}</Search> : rows}
          </Section>
        );
      })}
      {extra.map((k) => (
        <PropertyRow key={k} label={k} doc="Not in the schema" depth={depth} id={`row:${childPointer(path, k)}`}>
          <TextField value={JSON.stringify(value[k])} readOnly mono onEdit={() => {}} />
        </PropertyRow>
      ))}
    </>
  );
}

/** A field, with all of it shown when its own label, name or doc matches the search. */
function FieldView(props: { field: FieldDef; value: JsonValue | undefined; path: string; depth: number }) {
  const needle = useContext(Search);
  const view = <FieldValue {...props} />;
  return needle !== "" && fieldWords(props.field).toLowerCase().includes(needle) ? <Search value="">{view}</Search> : view;
}

function FieldValue({ field, value, path, depth }: { field: FieldDef; value: JsonValue | undefined; path: string; depth: number }) {
  const ctx = useCtx();
  const firstAsset = useFirstAsset();
  const { type, optional } = unwrapOption(field.type, field.optional);
  const label = labelOf(field.name);
  const doc = field.doc || undefined;
  const fallback = field.default as JsonValue | undefined;
  // Missing, with a default: show the default (what the cooker reads); editing sets the field.
  if ((value === undefined || value === null) && fallback !== undefined) {
    return (
      <ValueView
        control={fieldControl(ctx.schema, field)}
        label={label}
        doc={doc ? `${doc} (default)` : "Default"}
        value={fallback}
        path={path}
        depth={depth}
        readOnly={false}
        absent
      />
    );
  }
  if (value === undefined || value === null) {
    return (
      <PropertyRow
        label={label}
        doc={doc}
        depth={depth}
        id={`row:${path}`}
        action={
          <IconButton
            icon="add"
            label={`Add ${label}`}
            id={`add:${path}`}
            onClick={() => ctx.set(path, fieldDefault(ctx.schema, field, type, firstAsset))}
          />
        }
      >
        <span className="inspector-unset">{optional ? "Not set" : "Missing"}</span>
      </PropertyRow>
    );
  }
  // With a default, a changed value resets to it (a missing field reads as its default);
  // without one, an optional value can be removed.
  const action =
    fallback !== undefined ? (
      sameJson(value, fallback) ? undefined : (
        <IconButton
          icon="reset"
          label={`Reset ${label}`}
          title={`Reset to the default, ${JSON.stringify(fallback)}`}
          id={`reset:${path}`}
          onClick={() => ctx.remove(path)}
        />
      )
    ) : optional ? (
      <IconButton icon="remove" label={`Remove ${label}`} id={`remove:${path}`} onClick={() => ctx.remove(path)} />
    ) : undefined;
  return (
    <ValueView
      control={fieldControl(ctx.schema, field)}
      label={label}
      doc={doc}
      value={value}
      path={path}
      depth={depth}
      action={action}
      readOnly={false}
    />
  );
}

interface ValueProps {
  control: Control;
  label: string;
  doc?: string;
  value: JsonValue;
  path: string;
  depth: number;
  action?: ReactNode;
  readOnly: boolean;
  /** The field is missing and `value` is its default: adding to a list or map sets it. */
  absent?: boolean;
  /** A list or map entry: a struct entry is selected from its header. */
  entry?: boolean;
}

/** One value: a section for containers, a property row with a kit control otherwise. */
function ValueView(props: ValueProps) {
  const { control, label, doc, value, path, depth, action, entry } = props;
  const ctx = useCtx();
  const needle = useContext(Search);
  const section = (note: string | undefined, actions: ReactNode, body: ReactNode) => (
    <Section
      title={label}
      note={note}
      stateKey={`value:${ctx.doc}:${path}`}
      depth={depth}
      id={`toggle:${path}`}
      forceOpen={needle !== ""}
      selected={entry ? ctx.selected.has(path) : undefined}
      onSelect={entry ? (e) => ctx.select(path, modeOf(e)) : undefined}
      selectId={entry ? `select:${path}` : undefined}
      actions={
        actions || action ? (
          <>
            {actions}
            {action}
          </>
        ) : undefined
      }
    >
      {body}
    </Section>
  );
  switch (control.control) {
    case "struct":
      return isObject(value)
        ? section(undefined, null, <StructFields def={control.def} value={value} path={path} depth={depth + 1} />)
        : <Mismatch {...props} />;
    case "variant":
      return isObject(value) && typeof value[control.tag] === "string"
        ? section(value[control.tag] as string, null, <VariantFields control={control} value={value} path={path} depth={depth + 1} readOnly={props.readOnly} />)
        : <Mismatch {...props} />;
    case "list":
      if (Array.isArray(value) && ctx.summarized.has(path)) {
        return (
          <PropertyRow
            label={label}
            doc={doc}
            depth={depth}
            id={`row:${path}`}
            action={<AddToList of={control.of} path={path} absent={props.absent} />}
          >
            <span className="inspector-unset" data-fe-id={`summary:${path}`}>
              {count(value.length)}, chosen in the Outliner
            </span>
          </PropertyRow>
        );
      }
      return Array.isArray(value) ? section(count(value.length), <AddToList of={control.of} path={path} absent={props.absent} />, <ListEntries of={control.of} value={value} path={path} depth={depth + 1} />) : <Mismatch {...props} />;
    case "tuple":
      return Array.isArray(value)
        ? section(undefined, null, value.map((v, i) => (
            <ValueView
              key={i}
              control={controlFor(ctx.schema, control.of)}
              label={String(i)}
              value={v}
              path={childPointer(path, String(i))}
              depth={depth + 1}
              readOnly={props.readOnly}
            />
          )))
        : <Mismatch {...props} />;
    case "map":
      return isObject(value)
        ? section(count(Object.keys(value).length), <AddToMap control={control} value={value} path={path} absent={props.absent} />, <MapEntries control={control} value={value} path={path} depth={depth + 1} />)
        : <Mismatch {...props} />;
    default:
      return (
        <PropertyRow
          label={label}
          doc={doc}
          depth={depth}
          action={action}
          selected={ctx.selected.has(path)}
          onSelect={(e) => ctx.select(path, modeOf(e))}
          id={`row:${path}`}
        >
          <Leaf
            control={control}
            value={value}
            id={`value:${path}`}
            onEdit={(v, phase) => ctx.set(path, v, phase)}
            readOnly={props.readOnly}
            fallback={<Mismatch {...props} />}
          />
        </PropertyRow>
      );
  }
}

/** An internally tagged enum's value: which variant it is (changing it starts the new
 *  variant from its defaults), then that variant's fields. */
function VariantFields({
  control,
  value,
  path,
  depth,
  readOnly,
}: {
  control: Extract<Control, { control: "variant" }>;
  value: { [key: string]: JsonValue };
  path: string;
  depth: number;
  readOnly: boolean;
}) {
  const ctx = useCtx();
  const firstAsset = useFirstAsset();
  const name = value[control.tag] as string;
  const variant = control.variants.find((v) => v.name === name);
  const id = `${path}/${control.tag}`;
  return (
    <>
      <PropertyRow label={labelOf(control.tag)} doc={variant?.doc} depth={depth} id={`row:${id}`}>
        <EnumField
          value={name}
          options={control.variants.map((v) => (v.doc ? { value: v.name, doc: v.doc } : { value: v.name }))}
          readOnly={readOnly}
          id={`value:${id}`}
          onEdit={(next, phase) => {
            const chosen = control.variants.find((v) => v.name === next);
            if (chosen !== undefined && next !== name) ctx.set(path, variantDefault(ctx.schema, control.tag, chosen, 0, firstAsset), phase);
          }}
        />
      </PropertyRow>
      {variant !== undefined && <StructFields def={variant.def} value={value} path={path} depth={depth} tag={control.tag} />}
    </>
  );
}

function count(n: number): string {
  return n === 1 ? "1 item" : `${n} items`;
}

/** An edit of a leaf; `axis` when a vector's edit was to that axis alone. */
type LeafEdit = (value: Json, phase: EditPhase, axis?: number) => void;

interface LeafProps {
  control: Control;
  value: JsonValue;
  id: string;
  onEdit: LeafEdit;
  readOnly: boolean;
  fallback: ReactNode;
  /** Over a multi-selection: whether the values disagree, and per axis for vectors. */
  mixed?: Merged;
}

/** The kit control for a leaf value, or `fallback` when the value has another shape. */
function Leaf({ control, value, id, onEdit, readOnly, fallback, mixed }: LeafProps) {
  const edit = (v: Json, phase: EditPhase) => onEdit(v, phase);
  const vectorEdit: OnVectorEdit = (v, phase, axis) => onEdit(v, phase, axis);
  const differ = mixed?.mixed === true;
  const axes = differ ? (mixed?.axes ?? []) : undefined;
  const numbers = Array.isArray(value) && value.every((v) => typeof v === "number") ? (value as number[]) : null;
  switch (control.control) {
    case "checkbox":
      return typeof value === "boolean" ? <Checkbox value={value} readOnly={readOnly} id={id} mixed={differ} onEdit={edit} /> : fallback;
    case "number":
      return typeof value === "number" ? (
        <NumberField value={value} integer={control.integer} min={control.min} max={control.max} unit={control.unit} readOnly={readOnly} id={id} mixed={differ} onEdit={edit} />
      ) : fallback;
    case "slider":
      return typeof value === "number" ? (
        <SliderField value={value} integer={control.integer} min={control.min} max={control.max} unit={control.unit} readOnly={readOnly} id={id} mixed={differ} onEdit={edit} />
      ) : fallback;
    case "vector":
      return numbers !== null && numbers.length === control.len ? (
        <VectorField
          value={numbers}
          integer={control.integer}
          min={control.min}
          max={control.max}
          unit={control.unit}
          decimals={control.decimals}
          readOnly={readOnly}
          id={id}
          mixed={axes}
          onEdit={vectorEdit}
        />
      ) : fallback;
    case "direction":
      return numbers !== null && numbers.length === 3 ? (
        <DirectionField value={numbers} readOnly={readOnly} id={id} mixed={axes} onEdit={vectorEdit} />
      ) : fallback;
    case "rotation":
      return numbers !== null && numbers.length === 4 ? (
        <RotationField value={numbers} readOnly={readOnly} id={id} onEdit={edit} />
      ) : fallback;
    case "color":
      return numbers !== null && numbers.length === control.len ? (
        <ColorField value={numbers} max={control.max} readOnly={readOnly} id={id} mixed={axes} onEdit={vectorEdit} />
      ) : fallback;
    case "text":
      if (control.asset !== undefined && typeof value === "string") {
        return <AssetRefField kind={control.asset} value={value} readOnly={readOnly} id={id} mixed={differ} onEdit={edit} />;
      }
      return typeof value === "string" ? (
        <TextField
          value={value}
          mono={control.mono}
          readOnly={readOnly || control.readOnly}
          mixed={differ}
          placeholder={control.asset === undefined ? undefined : `${control.asset} GUID`}
          title={control.asset === undefined ? undefined : `A ${control.asset} asset, by GUID`}
          id={id}
          onEdit={edit}
        />
      ) : fallback;
    case "enum":
      return typeof value === "string" ? (
        <EnumField value={value} options={control.options} readOnly={readOnly} id={id} mixed={differ} onEdit={edit} />
      ) : fallback;
    default:
      return fallback;
  }
}

/** A value whose shape the schema does not expect (the cooker would refuse the file): shown
 *  as JSON so it can still be seen. */
function Mismatch({ label, doc, value, path, depth, action }: ValueProps) {
  return (
    <PropertyRow label={label} doc={doc ? `${doc} (unexpected value)` : "Unexpected value"} depth={depth} action={action} id={`row:${path}`}>
      <TextField value={JSON.stringify(value)} readOnly mono onEdit={() => {}} />
    </PropertyRow>
  );
}

/** A name to title a struct entry by: its `name` field, when it has one. */
function titleOf(value: JsonValue, fallback: string): string {
  return isObject(value) && typeof value.name === "string" && value.name !== "" ? `${fallback}: ${value.name}` : fallback;
}

function ListEntries({ of, value, path, depth }: { of: SchemaType; value: JsonValue[]; path: string; depth: number }) {
  const ctx = useCtx();
  const needle = useContext(Search);
  const control = controlFor(ctx.schema, unwrapOption(of).type);
  return (
    <>
      {value.slice(0, MAX_ENTRIES).map((v, i) => {
        const at = childPointer(path, String(i));
        if (!matchesSearch(ctx.schema, titleOf(v, String(i)), of, v, needle)) return null;
        return (
          <ValueView
            key={i}
            control={control}
            label={titleOf(v, String(i))}
            value={v}
            path={at}
            depth={depth}
            readOnly={false}
            entry
            action={<IconButton icon="remove" label={`Remove ${i}`} id={`remove:${at}`} onClick={() => ctx.remove(at)} />}
          />
        );
      })}
      {value.length > MAX_ENTRIES && <div className="inspector-more">{value.length - MAX_ENTRIES} more</div>}
    </>
  );
}

/** The first content asset of a kind, for references in values "Add" puts in. */
function useFirstAsset(): FirstAsset {
  const wb = useWorkbench();
  return useCallback((kind: string) => assetChoices(wb.files, kind)?.[0]?.guid, [wb.files]);
}

function AddToList({ of, path, absent }: { of: SchemaType; path: string; absent?: boolean }) {
  const ctx = useCtx();
  const firstAsset = useFirstAsset();
  return (
    <IconButton
      icon="add"
      label="Add an item"
      id={`add:${path}`}
      onClick={() => {
        const item = defaultFor(ctx.schema, of, {}, 0, firstAsset);
        if (absent) ctx.set(path, [item]);
        else ctx.insert(childPointer(path, "-"), item);
      }}
    />
  );
}

type MapControl = Extract<Control, { control: "map" }>;

function MapEntries({ control, value, path, depth }: { control: MapControl; value: { [key: string]: JsonValue }; path: string; depth: number }) {
  const ctx = useCtx();
  const needle = useContext(Search);
  const valueControl = controlFor(ctx.schema, unwrapOption(control.value).type);
  const entries = Object.entries(value);
  return (
    <>
      {entries.slice(0, MAX_ENTRIES).map(([k, v]) => {
        const at = childPointer(path, k);
        if (!matchesSearch(ctx.schema, `${labelOf(k)} ${k}`, control.value, v, needle)) return null;
        return (
          <ValueView
            key={k}
            control={valueControl}
            label={labelOf(k)}
            value={v}
            path={at}
            depth={depth}
            readOnly={false}
            entry
            action={<IconButton icon="remove" label={`Remove ${k}`} id={`remove:${at}`} onClick={() => ctx.remove(at)} />}
          />
        );
      })}
      {entries.length > MAX_ENTRIES && <div className="inspector-more">{entries.length - MAX_ENTRIES} more</div>}
    </>
  );
}

/** With enum keys: a menu of the keys not yet present. */
function AddToMap({ control, value, path, absent }: { control: MapControl; value: { [key: string]: JsonValue }; path: string; absent?: boolean }) {
  const ctx = useCtx();
  const firstAsset = useFirstAsset();
  const free = (control.keys ?? []).filter((k) => !(k.value in value));
  if (free.length === 0) return null;
  return (
    <div className="inspector-add-key" title="Add an entry">
      <EnumField
        value=""
        options={[{ value: "", label: "Add…" }, ...free.map((k) => ({ value: k.value, label: labelOf(k.value), doc: k.doc }))]}
        id={`add:${path}`}
        onEdit={(key) => {
          if (key === "") return;
          const entry = defaultFor(ctx.schema, control.value, {}, 0, firstAsset);
          if (absent) ctx.set(path, { ...value, [key]: entry });
          else ctx.set(childPointer(path, key), entry);
        }}
      />
    </div>
  );
}
