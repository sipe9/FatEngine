import type { State } from "./ipc/mirror.ts";
import { Button } from "./kit/index.ts";

interface Props {
  state: State;
  canSave: boolean;
  dirty: number;
  onUndo: () => void;
  onRedo: () => void;
  onSave: () => void;
  onSaveAll: () => void;
  onResetLayout: () => void;
}

export function Toolbar({ state, canSave, dirty, onUndo, onRedo, onSave, onSaveAll, onResetLayout }: Props) {
  return (
    <header className="toolbar">
      <img className="mark" src="./fatengine-icon.svg" alt="" width={22} height={22} />
      <span className="product">FatEngine Editor</span>
      <div className="tool-group">
        <Button
          id="toolbar:undo"
          disabled={state.undo === null}
          title={state.undo === null ? "Nothing to undo" : `Undo ${state.undo} (Ctrl+Z)`}
          onClick={onUndo}
        >
          Undo
        </Button>
        <Button
          id="toolbar:redo"
          disabled={state.redo === null}
          title={state.redo === null ? "Nothing to redo" : `Redo ${state.redo} (Ctrl+Y)`}
          onClick={onRedo}
        >
          Redo
        </Button>
      </div>
      <div className="tool-group">
        <Button id="toolbar:save" disabled={!canSave} title="Save (Ctrl+S)" onClick={onSave}>
          Save
        </Button>
        <Button
          id="toolbar:save-all"
          disabled={dirty === 0}
          title="Save all (Ctrl+Shift+S)"
          onClick={onSaveAll}
        >
          Save all
        </Button>
      </div>
      <span className="history" data-fe-id="toolbar:history">
        {state.undo === null ? "" : `Last edit: ${state.undo}`}
      </span>
      <Button variant="quiet" id="toolbar:reset-layout" title="Put the panels back where they started" onClick={onResetLayout}>
        Reset layout
      </Button>
    </header>
  );
}
