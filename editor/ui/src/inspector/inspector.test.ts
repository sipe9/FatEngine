import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { assetChoices, controlFor, defaultFor, fieldControl, fieldDefault, fieldWords, groupFields, labelOf, matchesSearch, sameJson, SLIDER_SPAN, unwrapOption, variantDefault } from "./controls.ts";
import { Edits } from "./edits.ts";
import { rootOf, type Schema, type SchemaType, type StructDef } from "./schema.ts";

const schema: Schema = JSON.parse(
  readFileSync(join(import.meta.dirname, "../../../schema/assets.schema.json"), "utf8"),
);

function struct(name: string): StructDef {
  const def = schema.types[name];
  assert.equal(def?.kind, "struct", name);
  return def as StructDef;
}

function field(type: string, name: string) {
  const f = struct(type).fields.find((x) => x.name === name);
  assert.ok(f, `${type}.${name}`);
  return f;
}

test("each kind of data gets its control", () => {
  const control = (t: string, f: string) => fieldControl(schema, field(t, f));
  assert.deepEqual(control("MapSettingsSource", "clear_color"), { control: "color", len: 3, max: 1 });
  assert.deepEqual(control("LightSource", "position"), { control: "vector", len: 3, integer: false, unit: "m" });
  assert.deepEqual(control("LightSource", "radius"), { control: "slider", integer: false, min: 0, max: 10, unit: "m" });
  assert.equal(control("LightSource", "shadows").control, "checkbox");
  assert.deepEqual(control("TextureBinding", "uv"), { control: "number", integer: true, min: 0, max: 1 });
  assert.deepEqual(control("MapSource", "schema_version"), { control: "number", integer: true, min: 0 });
  assert.deepEqual(control("MapSource", "guid"), { control: "text", mono: true, readOnly: true });
  assert.deepEqual(control("MapSource", "format"), { control: "text", mono: true, readOnly: true });
  assert.deepEqual(control("MapSource", "name"), { control: "text", mono: false, readOnly: false });
  assert.equal(control("MapSource", "settings").control, "struct");
  assert.deepEqual(control("TextureBinding", "texture"), { control: "text", mono: true, readOnly: false, asset: "texture" });
  // Authored degrees: three unbounded numbers, kept as typed. Imported quaternions: degrees too.
  assert.deepEqual(control("ScenePlacementSource", "rotation"), { control: "vector", len: 3, integer: false, unit: "°" });
  assert.deepEqual(control("SceneNode", "rotation"), { control: "rotation" });
  assert.deepEqual(control("SpotSource", "direction"), { control: "direction" });
  assert.deepEqual(control("LightingSource", "sun_direction"), { control: "direction" });
  assert.equal((control("SpotSource", "inner_degrees") as { unit?: string }).unit, "°", "a unit hint reads as its symbol");
});

test("a range too wide to drag across is a clamped number field, not a slider", () => {
  const lumens = fieldControl(schema, field("LightSource", "lumens"));
  assert.deepEqual(lumens, { control: "number", integer: false, min: 0, max: 10_000_000, unit: "lm" });
  assert.equal(controlFor(schema, { kind: "float", bits: 32 }, { min: 0, max: SLIDER_SPAN }).control, "slider");
  assert.equal(controlFor(schema, { kind: "float", bits: 32 }, { min: 0, max: SLIDER_SPAN + 1 }).control, "number");
});

test("enums list their variants, and a map keyed by an enum offers its keys", () => {
  const alpha = controlFor(schema, { kind: "named", name: "AlphaMode" });
  assert.deepEqual(alpha, { control: "enum", options: [{ value: "opaque" }, { value: "mask" }, { value: "blend" }] });
  const textures = fieldControl(schema, struct("MaterialSource").fields.find((f) => f.type.kind === "map") ?? assert.fail());
  assert.equal(textures.control, "map");
  assert.ok(textures.control === "map" && textures.keys?.some((k) => k.value === "base_color"));
});

test("options unwrap to their value's control and say they may be unset", () => {
  const notes = field("MapSource", "notes");
  assert.deepEqual(unwrapOption(notes.type, notes.optional), { type: { kind: "string" }, optional: true });
  assert.deepEqual(unwrapOption({ kind: "bool" }), { type: { kind: "bool" }, optional: false });
});

test("every field of every format has a control better than the JSON fallback", () => {
  for (const [name, def] of Object.entries(schema.types)) {
    if (def.kind !== "struct") continue;
    for (const f of def.fields) {
      assert.notEqual(fieldControl(schema, f).control, "json", `${name}.${f.name}`);
    }
  }
});

test("categories group fields after the uncategorized ones, in first-seen order", () => {
  const lighting = groupFields(struct("LightingSource")).map((g) => g.category);
  assert.deepEqual(lighting, ["Sun", "Sky", "Exposure", "Local lights", "Global illumination"]);
  const light = groupFields(struct("LightSource"));
  assert.deepEqual(light.map((g) => g.category), [undefined]);
  assert.equal(light[0]?.fields.length, struct("LightSource").fields.length);
});

test("defaults are valid starting values", () => {
  assert.deepEqual(defaultFor(schema, field("LightSource", "color").type, field("LightSource", "color").hints), [1, 1, 1]);
  assert.equal(defaultFor(schema, { kind: "float", bits: 32 }, { min: -10, max: -2 }), -2);
  assert.equal(defaultFor(schema, { kind: "named", name: "AlphaMode" }), "opaque");
  const light = defaultFor(schema, { kind: "named", name: "LightSource" });
  assert.deepEqual(Object.keys(light ?? {}).sort(), ["lumens", "position"]);
});

test("internally tagged enums pick a variant, then edit its fields", () => {
  const source = field("MaterialLayer", "source");
  const control = fieldControl(schema, source);
  assert.ok(control.control === "variant");
  assert.equal(control.tag, "type");
  assert.deepEqual(control.variants.map((v) => v.name), ["fill", "texture_set", "material"]);
  const fill = control.variants[0] ?? assert.fail();
  assert.ok(fill.def.fields.some((f) => f.name === "roughness"));
  // A new layer starts as a fill with its required values; a variant starts from its own.
  const layer = defaultFor(schema, { kind: "named", name: "MaterialLayer" }) as Record<string, unknown>;
  assert.deepEqual(layer.source, { type: "fill", base_color: [1, 1, 1, 1], metallic: 0, roughness: 0 });
  const set = control.variants[1] ?? assert.fail();
  assert.deepEqual(Object.keys(variantDefault(schema, control.tag, set) as object).sort(), ["base_color", "metallic", "roughness", "textures", "type"]);
  const mask = controlFor(schema, { kind: "named", name: "LayerMask" });
  assert.ok(mask.control === "variant" && mask.variants.some((v) => v.name === "source_alpha" && v.def.fields.length === 1));
});

test("references in new values point at the first asset of their kind", () => {
  const override = { kind: "named", name: "MaterialOverrideSource" } as const;
  assert.deepEqual(defaultFor(schema, override), { from: "", to: "" }, "no assets: empty, for the core to refuse");
  const first = (kind: string) => (kind === "material" ? "m1" : undefined);
  assert.deepEqual(defaultFor(schema, override, {}, 0, first), { from: "m1", to: "m1" });
  assert.deepEqual(defaultFor(schema, { kind: "list", of: override }, {}, 0, first), []);
});

test("a document's root type comes from its format field", () => {
  assert.equal(rootOf(schema, { format: "fe.map" }), schema.types.MapSource);
  assert.equal(rootOf(schema, { format: "fe.nope" }), undefined);
  assert.equal(rootOf(schema, [1, 2]), undefined);
});

/** A core that records calls; `refuse` makes execute fail for those values. */
function fakeCore(refuse: unknown[] = []) {
  const calls: string[] = [];
  let release: () => void = () => {};
  let gate: Promise<void> | null = null;
  const core = {
    calls,
    hold() {
      gate = new Promise((r) => {
        release = r;
      });
    },
    release: () => release(),
    async execute(_command: string, args: unknown, mergeKey?: string) {
      const value = (args as { value: unknown }).value;
      calls.push(mergeKey === undefined ? `execute ${value}` : `execute ${value} merge`);
      if (gate !== null) await gate;
      if (refuse.includes(value)) throw new Error(`refused ${value}`);
    },
    async seal() {
      calls.push("seal");
    },
    async undo() {
      calls.push("undo");
    },
  };
  return core;
}

const set = (value: number) => ({ doc: 1, path: "/x", value });

test("a drag is previews merged into one step, sealed by the commit", async () => {
  const core = fakeCore();
  const edits = new Edits(core, (e) => assert.fail(String(e)));
  edits.edit("1/x", "doc.set", set(1), "preview");
  await edits.idle();
  edits.edit("1/x", "doc.set", set(2), "preview");
  edits.edit("1/x", "doc.set", set(3), "commit");
  await edits.idle();
  assert.deepEqual(core.calls, ["execute 1 merge", "execute 3 merge", "seal"]);
});

test("a typed value is one plain execute", async () => {
  const core = fakeCore();
  const edits = new Edits(core, (e) => assert.fail(String(e)));
  edits.edit("1/x", "doc.set", set(5), "commit");
  await edits.idle();
  assert.deepEqual(core.calls, ["execute 5"]);
});

test("previews made while one is in flight collapse to the newest", async () => {
  const core = fakeCore();
  const edits = new Edits(core, (e) => assert.fail(String(e)));
  core.hold();
  edits.edit("1/x", "doc.set", set(1), "preview");
  while (core.calls.length === 0) await new Promise((r) => setImmediate(r));
  for (const v of [2, 3, 4]) edits.edit("1/x", "doc.set", set(v), "preview");
  core.release();
  await edits.idle();
  assert.deepEqual(core.calls, ["execute 1 merge", "execute 4 merge"]);
});

test("a preview cancelled before it is sent is dropped", async () => {
  const core = fakeCore();
  const edits = new Edits(core, (e) => assert.fail(String(e)));
  edits.edit("1/x", "doc.set", set(1), "preview");
  edits.edit("1/x", "doc.set", set(0), "cancel");
  await edits.idle();
  assert.deepEqual(core.calls, ["seal"]);
});

test("cancel undoes the previews, and does nothing to undo when none went through", async () => {
  const core = fakeCore([9]);
  const errors: unknown[] = [];
  const edits = new Edits(core, (e) => errors.push(e));
  edits.edit("1/x", "doc.set", set(1), "preview");
  await edits.idle();
  edits.edit("1/x", "doc.set", set(0), "cancel");
  await edits.idle();
  assert.deepEqual(core.calls, ["execute 1 merge", "undo"]);

  core.calls.length = 0;
  edits.edit("1/x", "doc.set", set(9), "preview");
  await edits.idle();
  edits.edit("1/x", "doc.set", set(0), "cancel");
  await edits.idle();
  assert.deepEqual(core.calls, ["execute 9 merge", "seal"]);
  assert.equal(errors.length, 1);
});

test("field names read as labels", () => {
  assert.equal(labelOf("sun_angle_degrees"), "Sun angle degrees");
  assert.equal(labelOf("ev100"), "EV100");
  assert.equal(labelOf("uv"), "UV");
  assert.equal(labelOf("texture_guid"), "Texture GUID");
});

test("fields with a serde default carry it, and adding uses it", () => {
  const scale = field("ScenePlacementSource", "scale");
  assert.equal(scale.default, 1);
  assert.equal(fieldDefault(schema, scale, scale.type), 1);
  assert.deepEqual(field("ScenePlacementSource", "rotation").default, [0, 0, 0]);
  // An Option has none: unset is its default, and adding falls back to a starting value.
  const notes = field("MapSource", "notes");
  assert.equal(notes.default, undefined);
  assert.equal(fieldDefault(schema, notes, unwrapOption(notes.type).type), "");
});

test("JSON equality ignores key order", () => {
  assert.ok(sameJson({ a: 1, b: [1, 2] }, { b: [1, 2], a: 1 }));
  assert.ok(!sameJson([1, 2], [2, 1]));
  assert.ok(!sameJson({ a: 1 }, { a: 1, b: 2 }));
  assert.ok(!sameJson([], {}));
  assert.ok(sameJson(1, 1.0));
});

test("search finds a property by label, name or doc, and the containers on the way to it", () => {
  const m = (type: string, name: string, value: unknown, needle: string) => {
    const f = field(type, name);
    return matchesSearch(schema, fieldWords(f), f.type, value, needle);
  };
  assert.ok(m("LightSource", "lumens", 1000, "lum"));
  assert.ok(m("LightSource", "lumens", 1000, "luminous power")); // the doc
  assert.ok(!m("LightSource", "lumens", 1000, "radius"));
  // Settings holds clear_color.
  assert.ok(m("MapSource", "settings", { clear_color: [0, 0, 0] }, "clear color"));
  // Lighting is unset, but would hold the sun: it shows, so the sun can be added.
  assert.ok(m("MapSettingsSource", "lighting", undefined, "sun lux"));
  // A map matches through its keys.
  const textures = struct("MaterialSource").fields.find((f) => f.type.kind === "map") ?? assert.fail();
  assert.ok(matchesSearch(schema, fieldWords(textures), textures.type, { base_color: { texture: "", uv: 0 } }, "base color"));
  assert.ok(!matchesSearch(schema, fieldWords(textures), textures.type, {}, "base color"));
  assert.ok(m("LightSource", "lumens", 1000, ""));
});

test("every asset kind a reference names is a format, and its files are the choices", () => {
  const kinds = new Set<string>();
  const visit = (t: SchemaType): void => {
    if (t.kind === "asset_ref") kinds.add(t.asset);
    if (t.kind === "array" || t.kind === "list" || t.kind === "option") visit(t.of);
    if (t.kind === "map") visit(t.value);
  };
  for (const def of Object.values(schema.types)) {
    if (def.kind === "struct") def.fields.forEach((f) => visit(f.type));
  }
  assert.deepEqual([...kinds].sort(), ["material", "mesh", "scene", "texture"]);
  for (const kind of kinds) assert.ok(schema.roots[`fe.${kind}`], `no fe.${kind} format`);

  const files = [
    { name: "Maps/Boot.fmap", path: "C:/c/Maps/Boot.fmap", format: "fe.map", guid: "a" },
    { name: "Scenes/Stage.fscene", path: "C:/c/Scenes/Stage.fscene", format: "fe.scene", guid: "b" },
    { name: "Scenes/Broken.fscene", path: "C:/c/Scenes/Broken.fscene" },
  ];
  assert.deepEqual(assetChoices(files, "scene"), [{ guid: "b", name: "Scenes/Stage.fscene" }]);
  assert.equal(assetChoices(null, "scene"), null);
  // Material instances count as materials (D-031).
  const materials = [
    { name: "Red.fmat", path: "C:/c/Red.fmat", format: "fe.material", guid: "m" },
    { name: "Red Glossy.fmi", path: "C:/c/Red Glossy.fmi", format: "fe.material_instance", guid: "i" },
  ];
  assert.deepEqual(assetChoices(materials, "material"), [
    { guid: "m", name: "Red.fmat" },
    { guid: "i", name: "Red Glossy.fmi" },
  ]);
  assert.deepEqual(assetChoices(materials, "material_instance"), [{ guid: "i", name: "Red Glossy.fmi" }]);
});
