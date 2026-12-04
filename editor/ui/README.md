# Editor UI

The FatEngine editor's frontend (D-007): React + TypeScript, built with Vite and hosted by
`fe-editor` in WebView2 (D-018). It holds no authoritative state: it renders what the editor
core sends and asks the core for every change ([docs/features/editor.md](../../docs/features/editor.md)).

- `src/ipc/`: the IPC client and state mirror, typed by the generated `../schema/ipc.d.ts`.
- `src/host.ts`: the bridge to `fe-editor` (`chrome.webview` messages).
- `src/kit/`: the shared UI kit: design tokens (`tokens.css`), one control per kind of data,
  rows, sections, panels and buttons. Build panels from these; `#gallery` shows them all.
- `src/inspector/`: the inspector, laid out from `../schema/assets.schema.json`; `controls.ts`
  is the table of schema type to control.
- `src/dock/`: the dock workspace (dockview): the panels, the saved layout, the Output Log.
- `src/*.tsx`: the app: toolbar, file list, status bar, the gallery.

Run it with `fe editor` from the repository root: it installs the packages, builds the UI and
the app, and opens the editor. For hot reload while working on the UI:

```
cd editor/ui
npm run dev                                   # Vite on http://localhost:5173
fe editor -- --ui-url http://localhost:5173   # from the repository root, in another terminal
```

The kit gallery needs no editor: open http://localhost:5173/#gallery in a browser.

`npm run check` type-checks (also run by `fe lint`), `npm test` runs the unit tests under
Node's type stripping (Node 22.18 or later), and `npm run build` writes `dist/`.
