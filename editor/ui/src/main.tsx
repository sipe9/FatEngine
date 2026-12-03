import "@fontsource-variable/atkinson-hyperlegible-next";
import "@fontsource-variable/atkinson-hyperlegible-mono";
import "./kit/tokens.css";
import "./kit/kit.css";
import "./styles.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App.tsx";
import { Gallery } from "./Gallery.tsx";
import { ClientContext } from "./editor.ts";
import { connect } from "./host.ts";

const root = createRoot(document.getElementById("root") as HTMLElement);
// #gallery: the kit's controls on their own, no host needed (see Gallery.tsx).
const client = location.hash === "#gallery" ? null : connect();
window.addEventListener("hashchange", () => location.reload());
if (location.hash === "#gallery") {
  root.render(
    <StrictMode>
      <Gallery />
    </StrictMode>,
  );
} else if (client === null) {
  root.render(
    <p className="no-host">
      This is the FatEngine editor's UI. Open it in fe-editor: <code>fe editor</code>, or{" "}
      <code>fe editor --ui-url http://localhost:5173</code> with this dev server. The kit's controls are at <a href="#gallery">#gallery</a>.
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
