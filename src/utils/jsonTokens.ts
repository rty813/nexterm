// Splitting pretty-printed JSON into coloured tokens (MongoDB documents).

export type JsonTokenKind = "key" | "string" | "number" | "bool" | "null" | "objectid" | "date" | "punct";

export interface JsonToken {
  kind: JsonTokenKind;
  text: string;
}

const TOKEN = /("(?:[^"\\]|\\.)*")(\s*:)?|(-?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?)|\b(true|false)\b|\b(null)\b|([^"\d\-tfn]+|[\s\S])/g;

/**
 * Tokens of `text` (JSON as `JSON.stringify(v, null, 2)` writes it). Extended JSON wrappers
 * are marked by the key before their value: the string after `"$oid":` is an ObjectId, after
 * `"$date":` / `"$numberLong":` a date / number.
 */
export function jsonTokens(text: string): JsonToken[] {
  const out: JsonToken[] = [];
  let lastKey = "";
  for (const m of text.matchAll(TOKEN)) {
    if (m[1] !== undefined) {
      if (m[2] !== undefined) {
        out.push({ kind: "key", text: m[1] }, { kind: "punct", text: m[2] });
        lastKey = m[1];
        continue;
      }
      const kind: JsonTokenKind = lastKey === '"$oid"' ? "objectid" : lastKey === '"$date"' ? "date" : /^"\$number/.test(lastKey) ? "number" : "string";
      out.push({ kind, text: m[1] });
    } else if (m[3] !== undefined) out.push({ kind: "number", text: m[3] });
    else if (m[4] !== undefined) out.push({ kind: "bool", text: m[4] });
    else if (m[5] !== undefined) out.push({ kind: "null", text: m[5] });
    else {
      const prev = out[out.length - 1];
      if (prev?.kind === "punct") prev.text += m[0];
      else out.push({ kind: "punct", text: m[0] });
      continue;
    }
    lastKey = "";
  }
  return out;
}
