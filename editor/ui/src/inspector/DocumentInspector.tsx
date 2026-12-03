// A document's properties, laid out from the cooker's schema: each field gets the kit control
// `controlFor` picks for its type, structs and categories become sections, optional fields
// can be added and removed, lists and maps gain and lose entries. Every edit is a core
// command (`doc.set`, `doc.insert`, `doc.remove`), checked by the cooker's rules; a drag is one
// undo step (see edits.ts). A document with no schema root falls back to the JSON tree.

import "./inspector.css";

import { createContext, type ReactNode, useContext, useMemo } from "react";
import type { DocumentState, Item, JsonValue } from "../../../schema/ipc";
import { useClient } from "../editor.ts";
import { JsonTree } from "../JsonTree.tsx";
import {
  Checkbox,
  ColorField,
  type EditPhase,
  EnumField,
  IconButton,
  NumberField,
  PropertyRow,
  Section,
  SliderField,
  TextField,
  VectorField,
} from "../kit/index.ts";
import { childPointer } from "../text.ts";
import { type Control, controlFor, defaultFor, fieldControl, groupFields, type Json, labelOf, unwrapOption } from "./controls.ts";
import { Edits } from "./edits.ts";
import { type FieldDef, rootOf, type Schema, type SchemaType, type StructDef } from "./schema.ts";
import { schema } from "./schemaData.ts";

interface Props {
  document: DocumentState;
  selection: readonly Item[];
  attempt: <T>(work: () => Promise<T>) => Promise<T | undefined>;
}

/** Entries shown in one list or map before the rest are summarized. */
const MAX_ENTRIES = 500;

interface Context {
  schema: Schema;
  doc: number;
  selected: ReadonlySet<string>;
  select: (path: string) => void;
  /** Sets the value at `path` (adding a missing field). */
  set: (path: string, value: Json, phase?: EditPhase) => void;
  insert: (path: string, value: Json) => void;
  remove: (path: string) => void;
}

const Ctx = createContext<Context | null>(null);

function useCtx(): Context {
  const c = useContext(Ctx);
  if (c === null) throw new Error("outside a DocumentInspector");
  return c;
}

export function DocumentInspector({ document, selection, attempt }: Props) {
  const client = useClient();
  const root = rootOf(schema, document.root);
  const edits = useMemo(
    () => new Edits(client, (e) => void attempt(() => Promise.reject(e instanceof Error ? e : new Error(String(e))))),
    [client, attempt],
  );
  const selected = new Set(selection.filter((s) => s.doc === document.doc).map((s) => s.path));
  const doc = document.doc;
  const ctx: Context = {
    schema,
    doc,
    selected,
    select: (path) => void attempt(() => client.execute("selection.set", { items: [{ doc, path }] })),
    set: (path, value, phase = "commit") => edits.edit(`${doc}:${path}`, "doc.set", { doc, path, value }, phase),
    insert: (path, value) => edits.edit(`${doc}:${path}`, "doc.insert", { doc, path, value }, "commit"),
    remove: (path) => edits.edit(`${doc}:${path}`, "doc.remove", { doc, path }, "commit"),
  };
  if (root === undefined || !isObject(document.root)) {
    return <JsonTree document={document} selection={selection} attempt={attempt} />;
  }
  return (
    <Ctx value={ctx}>
      <div className="inspector" aria-label={document.file} data-fe-id="inspector">
        <StructFields def={root} value={document.root} path="" depth={0} />
      </div>
    </Ctx>
  );
}

function isObject(value: unknown): value is { [key: string]: JsonValue } {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** A struct's fields: uncategorized ones as rows, then a sub-section per category. Fields the
 *  file has but the schema does not know are shown as JSON at the end. */
function StructFields({ def, value, path, depth }: { def: StructDef; value: { [key: string]: JsonValue }; path: string; depth: number }) {
  const known = new Set(def.fields.map((f) => f.name));
  const extra = Object.keys(value).filter((k) => !known.has(k));
  return (
    <>
      {groupFields(def).map((group) => {
        const rows = group.fields.map((f) => (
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
          >
            {rows}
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

function FieldView({ field, value, path, depth }: { field: FieldDef; value: JsonValue | undefined; path: string; depth: number }) {
  const ctx = useCtx();
  const { type, optional } = unwrapOption(field.type, field.optional);
  const label = labelOf(field.name);
  const doc = field.doc || undefined;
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
            onClick={() => ctx.set(path, defaultFor(ctx.schema, type, field.hints))}
          />
        }
      >
        <span className="inspector-unset">{optional ? "Not set" : "Missing"}</span>
      </PropertyRow>
    );
  }
  const remove = optional ? (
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
      action={remove}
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
}

/** One value: a section for containers, a property row with a kit control otherwise. */
function ValueView(props: ValueProps) {
  const { control, label, doc, value, path, depth, action } = props;
  const ctx = useCtx();
  const section = (note: string | undefined, actions: ReactNode, body: ReactNode) => (
    <Section
      title={label}
      note={note}
      stateKey={`value:${ctx.doc}:${path}`}
      depth={depth}
      id={`toggle:${path}`}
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
    case "list":
      return Array.isArray(value) ? section(count(value.length), <AddToList of={control.of} path={path} />, <ListEntries of={control.of} value={value} path={path} depth={depth + 1} />) : <Mismatch {...props} />;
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
        ? section(count(Object.keys(value).length), <AddToMap control={control} value={value} path={path} />, <MapEntries control={control} value={value} path={path} depth={depth + 1} />)
        : <Mismatch {...props} />;
    default:
      return (
        <PropertyRow
          label={label}
          doc={doc}
          depth={depth}
          action={action}
          selected={ctx.selected.has(path)}
          onSelect={() => ctx.select(path)}
          id={`row:${path}`}
        >
          <Leaf control={control} value={value} path={path} readOnly={props.readOnly} fallback={<Mismatch {...props} />} />
        </PropertyRow>
      );
  }
}

function count(n: number): string {
  return n === 1 ? "1 item" : `${n} items`;
}

/** The kit control for a leaf value, or `fallback` when the value has another shape. */
function Leaf({ control, value, path, readOnly, fallback }: { control: Control; value: JsonValue; path: string; readOnly: boolean; fallback: ReactNode }) {
  const ctx = useCtx();
  const id = `value:${path}`;
  const edit = (v: Json, phase: EditPhase) => ctx.set(path, v, phase);
  const numbers = Array.isArray(value) && value.every((v) => typeof v === "number") ? (value as number[]) : null;
  switch (control.control) {
    case "checkbox":
      return typeof value === "boolean" ? <Checkbox value={value} readOnly={readOnly} id={id} onEdit={edit} /> : fallback;
    case "number":
      return typeof value === "number" ? (
        <NumberField value={value} integer={control.integer} min={control.min} max={control.max} unit={control.unit} readOnly={readOnly} id={id} onEdit={edit} />
      ) : fallback;
    case "slider":
      return typeof value === "number" ? (
        <SliderField value={value} integer={control.integer} min={control.min} max={control.max} unit={control.unit} readOnly={readOnly} id={id} onEdit={edit} />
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
          onEdit={edit}
        />
      ) : fallback;
    case "color":
      return numbers !== null && numbers.length === control.len ? (
        <ColorField value={numbers} max={control.max} readOnly={readOnly} id={id} onEdit={edit} />
      ) : fallback;
    case "text":
      return typeof value === "string" ? (
        <TextField
          value={value}
          mono={control.mono}
          readOnly={readOnly || control.readOnly}
          placeholder={control.asset === undefined ? undefined : `${control.asset} GUID`}
          title={control.asset === undefined ? undefined : `A ${control.asset} asset, by GUID`}
          id={id}
          onEdit={edit}
        />
      ) : fallback;
    case "enum":
      return typeof value === "string" ? <EnumField value={value} options={control.options} readOnly={readOnly} id={id} onEdit={edit} /> : fallback;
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
  const control = controlFor(ctx.schema, unwrapOption(of).type);
  return (
    <>
      {value.slice(0, MAX_ENTRIES).map((v, i) => {
        const at = childPointer(path, String(i));
        return (
          <ValueView
            key={i}
            control={control}
            label={titleOf(v, String(i))}
            value={v}
            path={at}
            depth={depth}
            readOnly={false}
            action={<IconButton icon="remove" label={`Remove ${i}`} id={`remove:${at}`} onClick={() => ctx.remove(at)} />}
          />
        );
      })}
      {value.length > MAX_ENTRIES && <div className="inspector-more">{value.length - MAX_ENTRIES} more</div>}
    </>
  );
}

function AddToList({ of, path }: { of: SchemaType; path: string }) {
  const ctx = useCtx();
  return (
    <IconButton
      icon="add"
      label="Add an item"
      id={`add:${path}`}
      onClick={() => ctx.insert(childPointer(path, "-"), defaultFor(ctx.schema, of))}
    />
  );
}

type MapControl = Extract<Control, { control: "map" }>;

function MapEntries({ control, value, path, depth }: { control: MapControl; value: { [key: string]: JsonValue }; path: string; depth: number }) {
  const ctx = useCtx();
  const valueControl = controlFor(ctx.schema, unwrapOption(control.value).type);
  const entries = Object.entries(value);
  return (
    <>
      {entries.slice(0, MAX_ENTRIES).map(([k, v]) => {
        const at = childPointer(path, k);
        return (
          <ValueView
            key={k}
            control={valueControl}
            label={labelOf(k)}
            value={v}
            path={at}
            depth={depth}
            readOnly={false}
            action={<IconButton icon="remove" label={`Remove ${k}`} id={`remove:${at}`} onClick={() => ctx.remove(at)} />}
          />
        );
      })}
      {entries.length > MAX_ENTRIES && <div className="inspector-more">{entries.length - MAX_ENTRIES} more</div>}
    </>
  );
}

/** With enum keys: a menu of the keys not yet present. */
function AddToMap({ control, value, path }: { control: MapControl; value: { [key: string]: JsonValue }; path: string }) {
  const ctx = useCtx();
  const free = (control.keys ?? []).filter((k) => !(k.value in value));
  if (free.length === 0) return null;
  return (
    <div className="inspector-add-key" title="Add an entry">
      <EnumField
        value=""
        options={[{ value: "", label: "Add…" }, ...free.map((k) => ({ value: k.value, label: labelOf(k.value), doc: k.doc }))]}
        id={`add:${path}`}
        onEdit={(key) => {
          if (key !== "") ctx.set(childPointer(path, key), defaultFor(ctx.schema, control.value));
        }}
      />
    </div>
  );
}
