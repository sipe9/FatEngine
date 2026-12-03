// Arithmetic in number fields: "5+5", "2*(3-1)", "-0.5/2". A field evaluates what was typed
// when the edit commits. A leading "*" or "/" applies to the current value ("*2" doubles it).
// After WebModeler's evalArithmetic (same author, MIT).

/** The value of `input` (with `current` for a leading `*` or `/`), or `null` if it is not
 *  arithmetic or the result is not a finite number. */
export function evalArithmetic(input: string, current?: number): number | null {
  let s = input.replace(/\s+/g, "");
  if (s === "") return null;
  if ((s.startsWith("*") || s.startsWith("/")) && current !== undefined) {
    s = `(${current})${s}`;
  }
  const tokens = s.match(/\d*\.?\d+(?:e[+-]?\d+)?|[()+\-*/]/gi);
  if (tokens === null || tokens.join("") !== s) return null; // stray characters

  let i = 0;
  const expr = (): number | null => {
    let left = term();
    while (left !== null && (tokens[i] === "+" || tokens[i] === "-")) {
      const op = tokens[i++];
      const right = term();
      if (right === null) return null;
      left = op === "+" ? left + right : left - right;
    }
    return left;
  };
  const term = (): number | null => {
    let left = factor();
    while (left !== null && (tokens[i] === "*" || tokens[i] === "/")) {
      const op = tokens[i++];
      const right = factor();
      if (right === null) return null;
      left = op === "*" ? left * right : left / right;
    }
    return left;
  };
  const factor = (): number | null => {
    const t = tokens[i];
    if (t === undefined) return null;
    if (t === "+" || t === "-") {
      i++;
      const f = factor();
      return f === null ? null : t === "-" ? -f : f;
    }
    if (t === "(") {
      i++;
      const e = expr();
      if (e === null || tokens[i] !== ")") return null;
      i++;
      return e;
    }
    const n = Number(t);
    if (Number.isNaN(n)) return null;
    i++;
    return n;
  };

  const result = expr();
  return result === null || i !== tokens.length || !Number.isFinite(result) ? null : result;
}
