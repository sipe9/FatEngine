// Text helpers for labels, paths and messages (no React: Node tests them).

/** The file name of a path, for labels. */
export function baseName(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

/** The JSON Pointer of `key` under `parent` ("" is the root). */
export function childPointer(parent: string, key: string | number): string {
  return `${parent}/${String(key).replaceAll("~", "~0").replaceAll("/", "~1")}`;
}

/**
 * A message with each absolute file path shortened to its file name (the core's messages
 * name files in full; the status bar's tooltip keeps the full text).
 */
export function shortenPaths(text: string): string {
  const short = text.replace(/[A-Za-z]:[\\/][^\s:"']*[\\/]([^\\/\s:"']+)/g, "$1");
  // The model prefixes the file to a message that may start with it already.
  return short.replace(/^([^:]+): \1: /, "$1: ");
}

/** The message of a failed request, for a notice. */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
