import type { State } from "./ipc/mirror.ts";

interface Props {
  state: State;
  canSave: boolean;
  dirty: number;
  onUndo: () => void;
  onRedo: () => void;
  onSave: () => void;
  onSaveAll: () => void;
}

export function Toolbar({ state, canSave, dirty, onUndo, onRedo, onSave, onSaveAll }: Props) {
  return (
    <header className="toolbar">
      <img className="mark" src="./fatengine-icon.svg" alt="" width={22} height={22} />
      <span className="product">FatEngine Editor</span>
      <div className="tool-group">
        <button
          type="button"
          data-fe-id="toolbar:undo"
          disabled={state.undo === null}
          title={state.undo === null ? "Nothing to undo" : `Undo ${state.undo} (Ctrl+Z)`}
          onClick={onUndo}
        >
          Undo
        </button>
        <button
          type="button"
          data-fe-id="toolbar:redo"
          disabled={state.redo === null}
          title={state.redo === null ? "Nothing to redo" : `Redo ${state.redo} (Ctrl+Y)`}
          onClick={onRedo}
        >
          Redo
        </button>
      </div>
      <div className="tool-group">
        <button type="button" data-fe-id="toolbar:save" disabled={!canSave} title="Save (Ctrl+S)" onClick={onSave}>
          Save
        </button>
        <button
          type="button"
          data-fe-id="toolbar:save-all"
          disabled={dirty === 0}
          title="Save all (Ctrl+Shift+S)"
          onClick={onSaveAll}
        >
          Save all
        </button>
      </div>
      <span className="history" data-fe-id="toolbar:history">
        {state.undo === null ? "" : `Last edit: ${state.undo}`}
      </span>
    </header>
  );
}
