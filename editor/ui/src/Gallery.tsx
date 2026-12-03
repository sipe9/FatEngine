// The kit gallery (`#gallery`): every control in the rows it will sit in, wired to local state,
// with a log of the edit phases each one reports. It needs no host, so it opens in a plain
// browser from the Vite dev server: the place to polish a control once for every panel.

import "./gallery.css";

import { useState } from "react";
import {
  Button,
  Checkbox,
  ColorField,
  type EditPhase,
  EnumField,
  NumberField,
  type OnEdit,
  Panel,
  PropertyRow,
  Section,
  SliderField,
  TextField,
  VectorField,
} from "./kit/index.ts";

interface LogLine {
  n: number;
  name: string;
  phase: EditPhase;
  value: string;
}

/** A value with the kit's edit contract: preview shows it, commit keeps it, cancel restores. */
function useField<T>(name: string, initial: T, log: (name: string, phase: EditPhase, value: T) => void) {
  const [value, setValue] = useState(initial);
  const onEdit: OnEdit<T> = (next, phase) => {
    setValue(next);
    log(name, phase, next);
  };
  return { value, onEdit, changed: JSON.stringify(value) !== JSON.stringify(initial), reset: () => setValue(initial) };
}

const MODES = [
  { value: "Lit", doc: "Lighting and shadows" },
  { value: "Unlit", doc: "Base colour only" },
  { value: "Wireframe" },
];

export function Gallery() {
  const [lines, setLines] = useState<LogLine[]>([]);
  const log = (name: string, phase: EditPhase, value: unknown) =>
    setLines((old) => [
      { n: (old[0]?.n ?? 0) + 1, name, phase, value: JSON.stringify(value) },
      ...old.slice(0, 199),
    ]);

  const name = useField<string>("name", "Crate_01", log);
  const guid = useField<string>("guid", "5f0c2a9e-41d7-4b8e-9a63-0c7d2e5b1f44", log);
  const count = useField<number>("count", 12, log);
  const mass = useField<number>("mass", 25.5, log);
  const roughness = useField<number>("roughness", 0.5, log);
  const fov = useField<number>("fov", 60, log);
  const position = useField<number[]>("position", [1.5, 0, -3.25], log);
  const scale = useField<number[]>("scale", [1, 1, 1], log);
  const rotation = useField<number[]>("rotation", [0, 0, 0, 1], log);
  const tint = useField<number[]>("tint", [0.8, 0.45, 0.1, 1], log);
  const visible = useField<boolean>("visible", true, log);
  const shadows = useField<boolean>("shadows", false, log);
  const mode = useField<string>("mode", "Lit", log);

  return (
    <div className="gallery">
      <Panel title="Details" className="gallery-details">
        <Section title="Identity" stateKey="gallery/identity">
          <PropertyRow label="Name" doc="Shown in the outliner." changed={name.changed} onReset={name.reset}>
            <TextField {...name} id="name" />
          </PropertyRow>
          <PropertyRow label="GUID" doc="Stable identity; never edited.">
            <TextField {...guid} mono readOnly id="guid" />
          </PropertyRow>
          <PropertyRow label="Mode" changed={mode.changed} onReset={mode.reset}>
            <EnumField {...mode} options={MODES} id="mode" />
          </PropertyRow>
        </Section>
        <Section title="Transform" stateKey="gallery/transform">
          <PropertyRow label="Position" changed={position.changed} onReset={position.reset}>
            <VectorField {...position} unit="m" id="position" />
          </PropertyRow>
          <PropertyRow label="Rotation" doc="A quaternion, X Y Z W.">
            <VectorField {...rotation} decimals={4} id="rotation" />
          </PropertyRow>
          <PropertyRow label="Scale" changed={scale.changed} onReset={scale.reset}>
            <VectorField {...scale} uniform id="scale" />
          </PropertyRow>
        </Section>
        <Section title="Numbers" stateKey="gallery/numbers" note="type 2*3, +1, /2">
          <PropertyRow label="Count" doc="An unsigned integer." changed={count.changed} onReset={count.reset}>
            <NumberField {...count} integer min={0} id="count" />
          </PropertyRow>
          <PropertyRow label="Mass" changed={mass.changed} onReset={mass.reset}>
            <NumberField {...mass} min={0} unit="kg" id="mass" />
          </PropertyRow>
          <PropertyRow label="Roughness" doc="0 is a mirror, 1 fully diffuse." changed={roughness.changed} onReset={roughness.reset}>
            <SliderField {...roughness} min={0} max={1} id="roughness" />
          </PropertyRow>
          <PropertyRow label="Field of view" changed={fov.changed} onReset={fov.reset}>
            <SliderField {...fov} min={10} max={120} integer unit="°" id="fov" />
          </PropertyRow>
        </Section>
        <Section title="Surface" stateKey="gallery/surface">
          <PropertyRow label="Tint" changed={tint.changed} onReset={tint.reset}>
            <ColorField {...tint} id="tint" />
          </PropertyRow>
          <PropertyRow label="Visible">
            <Checkbox {...visible} id="visible" />
          </PropertyRow>
          <PropertyRow label="Shadows">
            <Checkbox {...shadows} label="Cast shadows" id="shadows" />
          </PropertyRow>
          <PropertyRow label="Mixed" doc="What a multi-selection that disagrees shows.">
            <NumberField value={0} mixed onEdit={(v, p) => log("mixed", p, v)} />
          </PropertyRow>
          <Section title="Nested struct" stateKey="gallery/nested" depth={1}>
            <PropertyRow label="Read-only" depth={1}>
              <NumberField value={3} readOnly onEdit={() => {}} />
            </PropertyRow>
          </Section>
        </Section>
        <div className="gallery-buttons">
          <Button variant="primary">Save</Button>
          <Button>Revert</Button>
          <Button variant="quiet">Details</Button>
          <Button disabled>Disabled</Button>
        </div>
      </Panel>
      <Panel
        title="Edits"
        className="gallery-log"
        actions={
          <Button variant="quiet" onClick={() => setLines([])}>
            Clear
          </Button>
        }
      >
        <ol className="gallery-lines">
          {lines.map((l) => (
            <li key={l.n} className={`phase-${l.phase}`}>
              <span className="gallery-phase">{l.phase}</span> {l.name} = {l.value}
            </li>
          ))}
        </ol>
      </Panel>
    </div>
  );
}
