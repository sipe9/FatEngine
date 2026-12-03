import "@fontsource-variable/atkinson-hyperlegible-next";
import "@fontsource-variable/atkinson-hyperlegible-mono";
import "./styles.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App.tsx";
import { ClientContext } from "./editor.ts";
import { connect } from "./host.ts";

const client = connect();
const root = createRoot(document.getElementById("root") as HTMLElement);
if (client === null) {
  root.render(
    <p className="no-host">
      This is the FatEngine editor's UI. Open it in fe-editor: <code>fe editor</code>, or{" "}
      <code>fe editor --ui-url http://localhost:5173</code> with this dev server.
    </p>,
  );
} else {
  root.render(
    <StrictMode>
      <ClientContext value={client}>
        <App />
      </ClientContext>
    </StrictMode>,
  );
}
