// The Stack panel (D-031 slice 3e): a material's layers as thumbnails over the properties,
// top layer first. Per layer: the stack up to it, its source alone and where it shows (its
// mask, opacity included); the material's colour above them. The host bakes the thumbnails
// from the document as it stands, unsaved edits included, with the bake's own evaluator, so a
// thumbnail is what the cook makes (base colour only for now). Up and down reorder layers
// (one undoable edit); a row's name selects its layer below.

import { useEffect, useRef, useState } from "react";
import type { StackPreviews } from "../../../schema/ipc";
import { useClient } from "../editor.ts";
import { IconButton } from "../kit/index.ts";
import type { Json } from "./controls.ts";
import { layersOf, moveLayer, resultOf, stackRows } from "./stack.ts";

/** Thumbnail side in texels (shown at half size and less, sharp on high-DPI screens). */
const SIZE = 96;
/** Edits within this long ask once. */
const SETTLE_MS = 200;

/** Keys of asks, rising across panels: a tab and Details may show one document, and the core
 *  keeps only a document's latest ask. */
let asked = 0;

interface Props {
  doc: number;
  root: Json;
  /** Sets the document's layer list (one edit). */
  setLayers: (layers: Json[]) => void;
  /** Selects layer `index` in the properties and shows it. */
  showLayer: (index: number) => void;
}

/** The latest thumbnails of `doc` while its value is `root`, and any error. Asks again once
 *  edits settle; an answer to an ask older than this panel's last is dropped, and one to a
 *  newer ask (another panel's, of the same document) is as good. */
function usePreviews(doc: number, root: Json) {
  const client = useClient();
  const latest = useRef(0);
  const [state, setState] = useState<{ previews: StackPreviews | null; error: string | null; pending: boolean }>({
    previews: null,
    error: null,
    pending: true,
  });
  useEffect(
    () =>
      client.onMaterialPreviews((answer) => {
        if (answer.doc !== doc || answer.key < latest.current) return;
        setState((old) => ({ previews: answer.previews ?? old.previews, error: answer.error, pending: false }));
      }),
    [client, doc],
  );
  useEffect(() => {
    setState((old) => ({ ...old, pending: true }));
    const timer = setTimeout(() => {
      asked += 1;
      latest.current = asked;
      client.materialPreviews(doc, latest.current, SIZE).catch((e: unknown) => {
        setState((old) => ({ ...old, error: e instanceof Error ? e.message : String(e), pending: false }));
      });
    }, SETTLE_MS);
    return () => clearTimeout(timer);
  }, [client, doc, root]);
  return state;
}

function Thumb({ src, label, id, big }: { src: string | undefined; label: string; id: string; big?: boolean }) {
  const className = big ? "stack-thumb big" : "stack-thumb";
  return src === undefined ? (
    <span className={`${className} empty`} title={label} data-fe-id={id} />
  ) : (
    <img className={className} src={src} alt={label} title={label} data-fe-id={id} draggable={false} />
  );
}

const SOURCES: Record<string, string> = { fill: "Fill", texture_set: "Texture set", material: "Material" };

export function StackPanel({ doc, root, setLayers, showLayer }: Props) {
  const { previews, error, pending } = usePreviews(doc, root);
  const layers = layersOf(root);
  const rows = stackRows(root, previews);
  const fits = previews !== null && previews.layers.length === layers.length;
  const move = (index: number, delta: -1 | 1) => {
    const next = moveLayer(layers, index, delta);
    if (next !== null) setLayers(next);
  };
  return (
    <section className="stack-panel" data-fe-id="stack:panel" aria-busy={pending}>
      <div className="stack-head">
        <Thumb src={fits ? resultOf(previews) : undefined} label="The material's colour" id="stack:result" big />
        <div className="stack-summary">
          <span className="stack-title">Stack</span>
          <span className="stack-note">
            {layers.length} {layers.length === 1 ? "layer" : "layers"}, base colour{pending ? ", baking..." : ""}
          </span>
          {error !== null && (
            <span className="stack-error" data-fe-id="stack:error">
              {error}
            </span>
          )}
        </div>
      </div>
      <ol className="stack-rows">
        {rows.map((row) => {
          const i = row.index;
          const key = i === null ? "base" : String(i);
          const thumbs =
            i === null ? (
              <>
                <Thumb src={previews?.base} label="The base: the material's own values" id="stack:thumb:base" />
                <span className="stack-thumb blank" />
                <span className="stack-thumb blank" />
              </>
            ) : (
              <>
                <Thumb src={row.previews?.after} label={`The stack up to ${row.name}`} id={`stack:thumb:${i}:after`} />
                <Thumb src={row.previews?.source} label={`${row.name} alone`} id={`stack:thumb:${i}:source`} />
                <Thumb src={row.previews?.mask} label={`Where ${row.name} shows`} id={`stack:thumb:${i}:mask`} />
              </>
            );
          return (
            <li key={key} className="stack-row" data-fe-id={`stack:row:${key}`}>
              {thumbs}
              {i === null ? (
                <span className="stack-name base">Base</span>
              ) : (
                <button type="button" className="stack-name" data-fe-id={`stack:show:${i}`} title={`Show ${row.name} below`} onClick={() => showLayer(i)}>
                  {row.name}
                </button>
              )}
              <span className="stack-facts">
                {i === null
                  ? "material values"
                  : [SOURCES[row.source] ?? row.source, row.masks === 0 ? "" : `${row.masks} ${row.masks === 1 ? "mask" : "masks"}`, row.opacity === 100 ? "" : `${row.opacity}%`]
                      .filter((t) => t !== "")
                      .join(", ")}
              </span>
              {i !== null && (
                <span className="stack-moves">
                  <IconButton icon="up" label={`Move ${row.name} up`} id={`stack:up:${i}`} disabled={i === layers.length - 1} onClick={() => move(i, 1)} />
                  <IconButton icon="down" label={`Move ${row.name} down`} id={`stack:down:${i}`} disabled={i === 0} onClick={() => move(i, -1)} />
                </span>
              )}
            </li>
          );
        })}
      </ol>
    </section>
  );
}
