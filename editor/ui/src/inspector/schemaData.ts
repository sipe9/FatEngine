// The asset schema, bundled into the UI at build time (it changes only with the cooker's
// formats, and the UI is rebuilt with them).

import text from "../../../schema/assets.schema.json?raw";
import type { Schema } from "./schema.ts";

export const schema: Schema = JSON.parse(text);
