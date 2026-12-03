// The editor UI's build (D-007). `npm run build` writes dist/, which fe-editor serves from
// a virtual host; `npm run dev` serves it with hot reload for `fe-editor --ui-url`.
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react()],
  // Relative asset URLs: dist/ is served from https://fe-editor.example/.
  base: "./",
  build: { outDir: "dist", emptyOutDir: true },
  // The inspector bundles ../schema/assets.schema.json.
  server: { port: 5173, strictPort: true, fs: { allow: [".."] } },
});
