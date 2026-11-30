// mongosh-style statements (`db.users.find({ age: { $gt: 18 } }).sort({ name: 1 })`) read into
// what the backend runs. Values are JavaScript literals with the shell's helpers (ObjectId("…"),
// ISODate("…"), /regex/i, NumberLong(…)); they become Extended JSON text, keys in order.

/** What went wrong; the editor shows `db.shell.err.<code>` with `detail`. */
export class ShellError extends Error {
  constructor(
    public code: string,
    public detail = ""
  ) {
    super(detail ? `${code}: ${detail}` : code);
  }
}

// ---- statements ----

export interface StmtRange {
  start: number;
  end: number;
}

const REGEX_BEFORE = new Set(["(", ",", "[", "{", ":", ";", "=", "!", "&", "|", "?", ""]);

/**
 * The statements of a script: they end at `;` or at a line end outside brackets, unless the next
 * line goes on with `.method()`. Comments-only parts are left out.
 */
export function splitShell(text: string): StmtRange[] {
  const out: StmtRange[] = [];
  let depth = 0;
  let start = -1;
  let lastEnd = -1;
  let prev = "";
  const close = () => {
    if (start >= 0) out.push({ start, end: lastEnd });
    start = -1;
    prev = "";
  };
  const code = (i: number, j: number, ch: string) => {
    if (start < 0) start = i;
    lastEnd = j;
    prev = ch;
  };
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "/" && text[i + 1] === "/") {
      while (i < text.length && text[i] !== "\n") i++;
      i--;
      continue;
    }
    if (c === "/" && text[i + 1] === "*") {
      const e = text.indexOf("*/", i + 2);
      i = e < 0 ? text.length : e + 1;
      continue;
    }
    if (c === '"' || c === "'" || c === "`") {
      const s = i;
      for (i++; i < text.length && text[i] !== c; i++) if (text[i] === "\\") i++;
      code(s, i + 1, c);
      continue;
    }
    if (c === "/" && REGEX_BEFORE.has(prev)) {
      const s = i;
      let cls = false;
      for (i++; i < text.length && text[i] !== "\n"; i++) {
        if (text[i] === "\\") i++;
        else if (text[i] === "[") cls = true;
        else if (text[i] === "]") cls = false;
        else if (text[i] === "/" && !cls) break;
      }
      while (/[a-z]/i.test(text[i + 1] ?? "")) i++;
      code(s, i + 1, "/");
      continue;
    }
    if (c === "(" || c === "[" || c === "{") depth++;
    else if (c === ")" || c === "]" || c === "}") depth = Math.max(0, depth - 1);
    if (depth === 0 && c === ";") {
      close();
      continue;
    }
    if (depth === 0 && c === "\n" && start >= 0) {
      let j = i + 1;
      while (j < text.length && /\s/.test(text[j])) j++;
      if (text[j] !== "." && prev !== "." && prev !== ",") close();
      continue;
    }
    if (/\s/.test(c)) continue;
    code(i, i + 1, c);
  }
  close();
  return out;
}

/** The statement at `pos` (or the one just before it), for "run current". */
export function statementAt(ranges: StmtRange[], pos: number): StmtRange | undefined {
  return ranges.find((r) => pos >= r.start && pos <= r.end) ?? [...ranges].reverse().find((r) => r.end <= pos) ?? ranges[0];
}

// ---- tokens ----

type Tok = { t: "id" | "str" | "num" | "regex" | "p"; v: string; flags?: string; at: number };

function tokenize(src: string): Tok[] {
  const out: Tok[] = [];
  let i = 0;
  const prevSig = () => {
    const p = out[out.length - 1];
    return p ? (p.t === "p" ? p.v : "x") : "";
  };
  while (i < src.length) {
    const c = src[i];
    if (/\s/.test(c)) {
      i++;
    } else if (c === "/" && src[i + 1] === "/") {
      while (i < src.length && src[i] !== "\n") i++;
    } else if (c === "/" && src[i + 1] === "*") {
      const e = src.indexOf("*/", i + 2);
      i = e < 0 ? src.length : e + 2;
    } else if (c === '"' || c === "'" || c === "`") {
      const at = i;
      let s = "";
      for (i++; i < src.length && src[i] !== c; i++) {
        if (src[i] !== "\\") {
          s += src[i];
          continue;
        }
        const n = src[++i];
        const simple: Record<string, string> = { n: "\n", t: "\t", r: "\r", b: "\b", f: "\f", v: "\v", "0": "\0" };
        if (n in simple) s += simple[n];
        else if (n === "u") {
          const m = /^\{([0-9a-f]+)\}|^([0-9a-f]{4})/i.exec(src.slice(i + 1));
          if (!m) throw new ShellError("badString");
          s += String.fromCodePoint(parseInt(m[1] ?? m[2], 16));
          i += m[0].length;
        } else if (n === "x") {
          s += String.fromCharCode(parseInt(src.slice(i + 1, i + 3), 16));
          i += 2;
        } else if (n === "\n") {
          /* line continuation */
        } else s += n;
      }
      if (i >= src.length) throw new ShellError("unclosedString");
      i++;
      out.push({ t: "str", v: s, at });
    } else if (c === "/" && REGEX_BEFORE.has(prevSig())) {
      const at = i;
      let cls = false;
      let pat = "";
      for (i++; ; i++) {
        if (i >= src.length || src[i] === "\n") throw new ShellError("unclosedRegex");
        const ch = src[i];
        if (ch === "\\") {
          pat += ch + src[++i];
          continue;
        }
        if (ch === "[") cls = true;
        else if (ch === "]") cls = false;
        else if (ch === "/" && !cls) break;
        pat += ch;
      }
      i++;
      let flags = "";
      while (/[a-z]/i.test(src[i] ?? "")) flags += src[i++];
      out.push({ t: "regex", v: pat, flags, at });
    } else if (/[0-9]/.test(c) || (c === "." && /[0-9]/.test(src[i + 1] ?? ""))) {
      const m = /^(0[xX][0-9a-fA-F]+|(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?)/.exec(src.slice(i))!;
      out.push({ t: "num", v: m[0], at: i });
      i += m[0].length;
    } else if (/[A-Za-z_$]/.test(c)) {
      const m = /^[A-Za-z_$][\w$]*/.exec(src.slice(i))!;
      out.push({ t: "id", v: m[0], at: i });
      i += m[0].length;
    } else if ("()[]{},:.;-+".includes(c)) {
      out.push({ t: "p", v: c, at: i });
      i++;
    } else {
      throw new ShellError("unexpected", c);
    }
  }
  return out;
}

// ---- values ----

/** A parsed argument: Extended JSON text (keys in order) and the value it reads as. */
export interface Arg {
  text: string;
  value: unknown;
}

const json = (s: string) => JSON.stringify(s);

class Reader {
  i = 0;
  constructor(public toks: Tok[]) {}
  peek(o = 0): Tok | undefined {
    return this.toks[this.i + o];
  }
  next(): Tok {
    const t = this.toks[this.i++];
    if (!t) throw new ShellError("unexpectedEnd");
    return t;
  }
  is(v: string, o = 0): boolean {
    const t = this.peek(o);
    return Boolean(t && t.t === "p" && t.v === v);
  }
  expect(v: string): void {
    const t = this.next();
    if (t.t !== "p" || t.v !== v) throw new ShellError("expected", `${v} ← ${t.v}`);
  }
  done(): boolean {
    return this.i >= this.toks.length;
  }

  /** One value as Extended JSON text. */
  value(): string {
    const t = this.next();
    if (t.t === "p") {
      if (t.v === "{") return this.object();
      if (t.v === "[") return this.array();
      if (t.v === "-" || t.v === "+") {
        const n = this.next();
        if (n.t !== "num") throw new ShellError("expected", `number ← ${n.v}`);
        return number(t.v === "-" ? `-${n.v}` : n.v);
      }
      throw new ShellError("unexpected", t.v);
    }
    if (t.t === "str") return json(t.v);
    if (t.t === "num") return number(t.v);
    if (t.t === "regex") return `{"$regularExpression": {"pattern": ${json(t.v)}, "options": ${json([...t.flags!].filter((f) => "imsxu".includes(f)).sort().join(""))}}}`;
    // identifiers: literals and the shell's helpers
    if (t.v === "true" || t.v === "false" || t.v === "null") return t.v;
    if (t.v === "undefined") return "null";
    if (t.v === "Infinity") return `{"$numberDouble": "Infinity"}`;
    if (t.v === "NaN") return `{"$numberDouble": "NaN"}`;
    if (t.v === "new") return this.helper(this.next());
    return this.helper(t);
  }

  object(): string {
    const parts: string[] = [];
    while (!this.is("}")) {
      const k = this.next();
      let key: string;
      if (k.t === "id" || k.t === "str" || k.t === "num") key = k.v;
      else if (k.t === "p" && k.v === "[") {
        const s = this.next();
        if (s.t !== "str") throw new ShellError("badKey", s.v);
        key = s.v;
        this.expect("]");
      } else throw new ShellError("badKey", k.v);
      // `{ name }` shorthand needs variables: not supported
      this.expect(":");
      parts.push(`${json(key)}: ${this.value()}`);
      if (!this.is("}")) this.expect(",");
    }
    this.expect("}");
    return `{${parts.join(", ")}}`;
  }

  array(): string {
    const parts: string[] = [];
    while (!this.is("]")) {
      parts.push(this.value());
      if (!this.is("]")) this.expect(",");
    }
    this.expect("]");
    return `[${parts.join(", ")}]`;
  }

  /** Arguments of a call (the `(` read): their texts. */
  args(): string[] {
    const out: string[] = [];
    while (!this.is(")")) {
      out.push(this.value());
      if (!this.is(")")) this.expect(",");
    }
    this.expect(")");
    return out;
  }

  helper(t: Tok): string {
    if (t.t !== "id") throw new ShellError("unexpected", t.v);
    const name = t.v;
    if (name === "Date" && this.is(".") && this.peek(1)?.v === "now") {
      this.i += 2;
      this.expect("(");
      this.args();
      return `{"$date": {"$numberLong": "${Date.now()}"}}`;
    }
    if (!this.is("(")) throw new ShellError("unknownName", name);
    this.next();
    const a = this.args().map((x) => JSON.parse(x) as unknown);
    const str = (i: number) => {
      const v = a[i];
      if (typeof v === "string") return v;
      if (typeof v === "number") return String(v);
      throw new ShellError("helperArg", name);
    };
    switch (name) {
      case "ObjectId":
      case "ObjectID": {
        if (!a.length) return `{"$oid": ${json(newObjectId())}}`;
        const hex = str(0);
        if (!/^[0-9a-f]{24}$/i.test(hex)) throw new ShellError("badObjectId", hex);
        return `{"$oid": ${json(hex.toLowerCase())}}`;
      }
      case "ISODate":
      case "Date": {
        let ms: number;
        if (!a.length) ms = Date.now();
        else if (typeof a[0] === "number") ms = a.length > 1 ? Date.UTC(...(a as [number, number])) : (a[0] as number);
        else ms = Date.parse(str(0));
        if (Number.isNaN(ms)) throw new ShellError("badDate", String(a[0]));
        return `{"$date": {"$numberLong": "${Math.trunc(ms)}"}}`;
      }
      case "NumberLong":
      case "Long": {
        const s = str(0);
        if (!/^[-+]?\d+$/.test(s)) throw new ShellError("helperArg", name);
        return `{"$numberLong": ${json(s.replace(/^\+/, ""))}}`;
      }
      case "NumberInt":
      case "Int32": {
        const n = Number(str(0));
        if (!Number.isInteger(n)) throw new ShellError("helperArg", name);
        return `{"$numberInt": "${n}"}`;
      }
      case "NumberDecimal":
      case "Decimal128":
        return `{"$numberDecimal": ${json(str(0))}}`;
      case "Double":
        return `{"$numberDouble": ${json(String(Number(str(0))))}}`;
      case "UUID":
        return `{"$uuid": ${json(str(0).toLowerCase())}}`;
      case "Timestamp": {
        const [tt, ii] = a.length === 1 && a[0] && typeof a[0] === "object" ? [(a[0] as { t: number }).t, (a[0] as { i: number }).i] : [a[0], a[1]];
        return `{"$timestamp": {"t": ${Number(tt) || 0}, "i": ${Number(ii) || 0}}}`;
      }
      case "BinData":
        return `{"$binary": {"base64": ${json(str(1))}, "subType": ${json(Number(a[0]).toString(16).padStart(2, "0"))}}}`;
      case "MinKey":
        return `{"$minKey": 1}`;
      case "MaxKey":
        return `{"$maxKey": 1}`;
      case "RegExp":
        return `{"$regularExpression": {"pattern": ${json(str(0))}, "options": ${json(a[1] === undefined ? "" : str(1))}}}`;
      default:
        throw new ShellError("unknownName", name);
    }
  }
}

function number(text: string): string {
  if (/^-?0[xX]/.test(text)) return String(parseInt(text, 16));
  const t = text.startsWith(".") ? `0${text}` : text.startsWith("-.") ? `-0${text.slice(1)}` : text;
  return /\.$/.test(t) ? t.slice(0, -1) : t;
}

let oidCounter = Math.floor(Math.random() * 0xffffff);
function newObjectId(): string {
  const time = Math.floor(Date.now() / 1000).toString(16).padStart(8, "0");
  const rand = Array.from({ length: 5 }, () => Math.floor(Math.random() * 256).toString(16).padStart(2, "0")).join("");
  oidCounter = (oidCounter + 1) % 0xffffff;
  return time + rand + oidCounter.toString(16).padStart(6, "0");
}

/** A JavaScript literal (`{ a: 1, d: ISODate("…") }`) as Extended JSON text. */
export function shellValue(src: string): string {
  const r = new Reader(tokenize(src));
  const v = r.value();
  if (!r.done()) throw new ShellError("unexpected", r.peek()!.v);
  return v;
}

// ---- statements as plans ----

/** Documents a find shows when it has no `.limit()`. */
export const SHELL_FIND_LIMIT = 1000;

export type ShellRisk = "dropCollection" | "dropDatabase" | "deleteAll" | "updateAll" | "dropIndexes";

export type ShellPlan =
  | { op: "use"; database: string }
  | { op: "value"; value: unknown }
  | { op: "find"; database: string; collection: string; filter: string; sort: string; projection: string; skip: number; limit: number; one: boolean }
  | { op: "count"; database: string; collection: string; filter: string }
  | { op: "aggregate"; database: string; collection: string; pipeline: string }
  | {
      op: "command";
      database: string;
      command: string;
      /** Show this field of the reply (`values` of distinct, `databases` of listDatabases). */
      pick?: string;
      /** Show only the names of the listed documents (show collections). */
      names?: boolean;
      risk?: ShellRisk;
      /** What a risky statement acts on (the confirmation names it). */
      target?: string;
    };

type Seg = { prop: string } | { call: string[] };

/** The statement's chain: `db`, then `.name` / `["name"]` / `(args)` parts. */
function chain(r: Reader): Seg[] {
  const segs: Seg[] = [];
  const head = r.next();
  if (head.t !== "id") throw new ShellError("notDb", head.v);
  segs.push({ prop: head.v });
  while (!r.done() && !r.is(";")) {
    if (r.is(".")) {
      r.next();
      const n = r.next();
      if (n.t !== "id") throw new ShellError("expected", `name ← ${n.v}`);
      segs.push({ prop: n.v });
    } else if (r.is("[")) {
      r.next();
      const n = r.next();
      if (n.t !== "str") throw new ShellError("expected", `"name" ← ${n.v}`);
      r.expect("]");
      segs.push({ prop: n.v });
    } else if (r.is("(")) {
      r.next();
      segs.push({ call: r.args() });
    } else throw new ShellError("unexpected", r.peek()!.v);
  }
  return segs;
}

const parse = (text: string): unknown => JSON.parse(text);
const isEmptyDoc = (text: string | undefined) => {
  if (text === undefined) return true;
  const v = parse(text);
  return Boolean(v && typeof v === "object" && !Array.isArray(v) && !Object.keys(v as object).length);
};
const asDoc = (text: string | undefined, what: string): string => {
  if (text === undefined) return "{}";
  const v = parse(text);
  if (!v || typeof v !== "object" || Array.isArray(v)) throw new ShellError("needDoc", what);
  return text;
};
const asString = (text: string | undefined, what: string): string => {
  const v = text === undefined ? undefined : parse(text);
  if (typeof v !== "string") throw new ShellError("needString", what);
  return v;
};
const asCount = (text: string | undefined, what: string): number => {
  const v = text === undefined ? undefined : parse(text);
  const n = typeof v === "number" ? v : v && typeof v === "object" ? Number(Object.values(v)[0]) : NaN;
  if (!Number.isInteger(n) || n < 0) throw new ShellError("needCount", what);
  return n;
};
/** Fields of an options document, each as JSON text. */
const options = (text: string | undefined): Record<string, string> => {
  if (text === undefined) return {};
  const v = parse(text);
  if (!v || typeof v !== "object" || Array.isArray(v)) throw new ShellError("needDoc", "options");
  return Object.fromEntries(Object.entries(v as Record<string, unknown>).map(([k, x]) => [k, JSON.stringify(x)]));
};
const fields = (o: Record<string, string>, keys: string[]) =>
  keys.filter((k) => k in o).map((k) => `, ${json(k)}: ${o[k]}`).join("");

/** The automatic name of an index on `keys` (`a_1_b_-1`). */
function indexName(keysText: string): string {
  const v = parse(keysText) as Record<string, unknown>;
  return Object.entries(v)
    .map(([k, x]) => `${k}_${x && typeof x === "object" ? Object.values(x as object)[0] : x}`)
    .join("_");
}

/** Methods offered after `db.` and after `db.<collection>.` (completion). */
export const DB_METHODS = [
  "getCollection", "getCollectionNames", "getCollectionInfos", "runCommand", "adminCommand", "stats", "createCollection", "createView",
  "dropDatabase", "getName", "version", "serverStatus", "hostInfo", "currentOp", "getUsers", "getSiblingDB",
];
export const COLLECTION_METHODS = [
  "find", "findOne", "aggregate", "countDocuments", "estimatedDocumentCount", "count", "distinct", "insertOne", "insertMany", "updateOne",
  "updateMany", "replaceOne", "deleteOne", "deleteMany", "findOneAndUpdate", "findOneAndReplace", "findOneAndDelete", "createIndex",
  "getIndexes", "dropIndex", "dropIndexes", "stats", "drop", "renameCollection",
];
export const CURSOR_METHODS = ["sort", "limit", "skip", "projection", "count", "explain", "pretty", "toArray"];

/** One statement (`text` of one range) as what to run on `database` (the editor's). */
export function planStatement(text: string, database: string): ShellPlan {
  const src = text.trim().replace(/;\s*$/, "");
  const use = /^use\s+([^\s;]+)$/.exec(src);
  if (use) return { op: "use", database: use[1].replace(/^["']|["']$/g, "") };
  const show = /^show\s+(\w+)$/.exec(src);
  if (show) {
    switch (show[1]) {
      case "dbs":
      case "databases":
        return { op: "command", database: "admin", command: `{"listDatabases": 1}`, pick: "databases" };
      case "collections":
      case "tables":
        return { op: "command", database, command: `{"listCollections": 1, "nameOnly": true}`, names: true };
      case "users":
        return { op: "command", database, command: `{"usersInfo": 1}`, pick: "users" };
      case "roles":
        return { op: "command", database, command: `{"rolesInfo": 1}`, pick: "roles" };
      default:
        throw new ShellError("unknownShow", show[1]);
    }
  }

  const r = new Reader(tokenize(src));
  const segs = chain(r);
  if (!r.done()) throw new ShellError("unexpected", r.peek()!.v);
  if ((segs[0] as { prop: string }).prop !== "db") throw new ShellError("notDb", (segs[0] as { prop: string }).prop);
  let db = database;
  let i = 1;
  const prop = (k: number) => (segs[k] && "prop" in segs[k] ? (segs[k] as { prop: string }).prop : undefined);
  const call = (k: number) => (segs[k] && "call" in segs[k] ? (segs[k] as { call: string[] }).call : undefined);

  // db.getSiblingDB("x").… runs on another database
  while (prop(i) === "getSiblingDB" && call(i + 1)) {
    db = asString(call(i + 1)![0], "getSiblingDB");
    i += 2;
  }
  let collection: string | undefined;
  if (prop(i) === "getCollection" && call(i + 1)) {
    collection = asString(call(i + 1)![0], "getCollection");
    i += 2;
  } else if (prop(i) !== undefined && call(i + 1) && DB_METHODS.includes(prop(i)!)) {
    if (segs.length > i + 2) throw new ShellError("unexpected", prop(i + 2) ?? "(");
    return dbMethod(db, prop(i)!, call(i + 1)!);
  } else if (prop(i) !== undefined) {
    collection = prop(i);
    i += 1;
  }
  if (collection === undefined) throw new ShellError("noMethod");
  const method = prop(i);
  const args = call(i + 1);
  if (!method || !args) throw new ShellError("noMethod");
  const rest: { name: string; args: string[] }[] = [];
  for (let k = i + 2; k < segs.length; k += 2) {
    const n = prop(k);
    const a = call(k + 1);
    if (!n || !a) throw new ShellError("noMethod");
    rest.push({ name: n, args: a });
  }
  return collectionMethod(db, collection, method, args, rest);
}

function dbMethod(db: string, method: string, a: string[]): ShellPlan {
  const cmd = (command: string, extra: Partial<Extract<ShellPlan, { op: "command" }>> = {}): ShellPlan => ({ op: "command", database: db, command, ...extra });
  switch (method) {
    case "runCommand":
    case "adminCommand": {
      const target = method === "adminCommand" ? "admin" : db;
      const v = a[0] === undefined ? undefined : parse(a[0]);
      const text = typeof v === "string" ? `{${json(v)}: 1}` : asDoc(a[0], method);
      return { op: "command", database: target, command: text };
    }
    case "getCollectionNames":
      return cmd(`{"listCollections": 1, "nameOnly": true}`, { names: true });
    case "getCollectionInfos":
      return cmd(`{"listCollections": 1, "filter": ${asDoc(a[0], "filter")}}`);
    case "stats":
      return cmd(`{"dbStats": 1}`);
    case "createCollection":
      return cmd(`{"create": ${json(asString(a[0], "name"))}${a[1] ? `, ${asDoc(a[1], "options").slice(1, -1)}` : ""}}`.replace(/, }$/, "}"));
    case "createView":
      return cmd(`{"create": ${json(asString(a[0], "name"))}, "viewOn": ${json(asString(a[1], "source"))}, "pipeline": ${a[2] ?? "[]"}}`);
    case "dropDatabase":
      return cmd(`{"dropDatabase": 1}`, { risk: "dropDatabase", target: db });
    case "getName":
      return { op: "value", value: db };
    case "version":
      return cmd(`{"buildInfo": 1}`, { pick: "version" });
    case "serverStatus":
      return cmd(`{"serverStatus": 1}`);
    case "hostInfo":
      return cmd(`{"hostInfo": 1}`);
    case "currentOp":
      return { op: "command", database: "admin", command: `{"currentOp": 1}`, pick: "inprog" };
    case "getUsers":
      return cmd(`{"usersInfo": 1}`, { pick: "users" });
    default:
      throw new ShellError("unknownMethod", method);
  }
}

function collectionMethod(db: string, coll: string, method: string, a: string[], rest: { name: string; args: string[] }[]): ShellPlan {
  const c = json(coll);
  const cmd = (command: string, extra: Partial<Extract<ShellPlan, { op: "command" }>> = {}): ShellPlan => ({ op: "command", database: db, command, ...extra });
  const noChain = () => {
    if (rest.length) throw new ShellError("unknownMethod", rest[0].name);
  };
  switch (method) {
    case "find":
    case "findOne": {
      let filter = asDoc(a[0], "filter");
      let projection = a[1] === undefined ? "" : asDoc(a[1], "projection");
      let sort = "";
      let skip = 0;
      let limit = method === "findOne" ? 1 : SHELL_FIND_LIMIT;
      let limited = method === "findOne";
      for (const step of rest) {
        switch (step.name) {
          case "sort":
            sort = asDoc(step.args[0], "sort");
            break;
          case "limit":
            limit = asCount(step.args[0], "limit") || SHELL_FIND_LIMIT;
            limited = true;
            break;
          case "skip":
            skip = asCount(step.args[0], "skip");
            break;
          case "projection":
            projection = asDoc(step.args[0], "projection");
            break;
          case "count":
          case "itcount":
            return { op: "count", database: db, collection: coll, filter };
          case "explain": {
            const parts = [`"find": ${c}`, `"filter": ${filter}`];
            if (sort) parts.push(`"sort": ${sort}`);
            if (projection) parts.push(`"projection": ${projection}`);
            if (skip) parts.push(`"skip": ${skip}`);
            if (limited) parts.push(`"limit": ${limit}`);
            const verbosity = step.args[0] === undefined ? "queryPlanner" : asString(step.args[0], "explain");
            return cmd(`{"explain": {${parts.join(", ")}}, "verbosity": ${json(verbosity)}}`);
          }
          case "pretty":
          case "toArray":
            break;
          default:
            throw new ShellError("unknownMethod", step.name);
        }
      }
      if (filter === "{}") filter = "";
      return { op: "find", database: db, collection: coll, filter, sort, projection, skip, limit, one: method === "findOne" };
    }
    case "aggregate": {
      const pipeline = a[0] ?? "[]";
      if (!Array.isArray(parse(pipeline))) throw new ShellError("needArray", "pipeline");
      for (const step of rest) if (step.name !== "toArray" && step.name !== "pretty") throw new ShellError("unknownMethod", step.name);
      return { op: "aggregate", database: db, collection: coll, pipeline };
    }
    case "countDocuments":
    case "count":
      noChain();
      return { op: "count", database: db, collection: coll, filter: isEmptyDoc(a[0]) ? "" : asDoc(a[0], "filter") };
    case "estimatedDocumentCount":
      noChain();
      return { op: "count", database: db, collection: coll, filter: "" };
    case "distinct":
      noChain();
      return cmd(`{"distinct": ${c}, "key": ${json(asString(a[0], "field"))}, "query": ${asDoc(a[1], "filter")}}`, { pick: "values" });
    case "insertOne":
      noChain();
      return cmd(`{"insert": ${c}, "documents": [${asDoc(a[0], "document")}]}`);
    case "insertMany": {
      noChain();
      const docs = a[0] ?? "";
      const v = docs ? parse(docs) : undefined;
      if (!Array.isArray(v) || !v.length) throw new ShellError("needArray", "documents");
      const o = options(a[1]);
      return cmd(`{"insert": ${c}, "documents": ${docs}${fields(o, ["ordered"])}}`);
    }
    case "updateOne":
    case "updateMany":
    case "replaceOne": {
      noChain();
      const q = asDoc(a[0], "filter");
      const u = a[1];
      if (u === undefined) throw new ShellError("needDoc", "update");
      const uv = parse(u);
      if (!uv || typeof uv !== "object") throw new ShellError("needDoc", "update");
      const isOperators = !Array.isArray(uv) && Object.keys(uv).some((k) => k.startsWith("$"));
      if (method === "replaceOne" && (Array.isArray(uv) || isOperators)) throw new ShellError("replaceOperators");
      if (method !== "replaceOne" && !Array.isArray(uv) && !isOperators) throw new ShellError("updateOperators");
      const o = options(a[2]);
      const multi = method === "updateMany";
      const risk = multi && isEmptyDoc(q) ? { risk: "updateAll" as const, target: coll } : {};
      return cmd(`{"update": ${c}, "updates": [{"q": ${q}, "u": ${u}, "multi": ${multi}${fields(o, ["upsert", "arrayFilters", "collation", "hint"])}}]}`, risk);
    }
    case "deleteOne":
    case "deleteMany": {
      noChain();
      const q = asDoc(a[0], "filter");
      const o = options(a[1]);
      const risk = isEmptyDoc(q) ? { risk: "deleteAll" as const, target: coll } : {};
      return cmd(`{"delete": ${c}, "deletes": [{"q": ${q}, "limit": ${method === "deleteOne" ? 1 : 0}${fields(o, ["collation", "hint"])}}]}`, risk);
    }
    case "findOneAndUpdate":
    case "findOneAndReplace":
    case "findOneAndDelete": {
      noChain();
      const q = asDoc(a[0], "filter");
      const del = method === "findOneAndDelete";
      const o = options(del ? a[1] : a[2]);
      const parts = [`"findAndModify": ${c}`, `"query": ${q}`];
      if (del) parts.push(`"remove": true`);
      else {
        if (a[1] === undefined) throw new ShellError("needDoc", "update");
        parts.push(`"update": ${a[1]}`);
        const after = o.returnNewDocument === "true" || o.returnDocument === '"after"';
        parts.push(`"new": ${after}`);
        if (o.upsert) parts.push(`"upsert": ${o.upsert}`);
      }
      if (o.sort) parts.push(`"sort": ${o.sort}`);
      if (o.projection) parts.push(`"fields": ${o.projection}`);
      return cmd(`{${parts.join(", ")}}`, { pick: "value" });
    }
    case "createIndex": {
      noChain();
      const keys = asDoc(a[0], "keys");
      if (isEmptyDoc(keys)) throw new ShellError("needDoc", "keys");
      const o = options(a[1]);
      const name = o.name ? (JSON.parse(o.name) as string) : indexName(keys);
      const more = Object.entries(o)
        .filter(([k]) => k !== "name")
        .map(([k, v]) => `, ${json(k)}: ${v}`)
        .join("");
      return cmd(`{"createIndexes": ${c}, "indexes": [{"key": ${keys}, "name": ${json(name)}${more}}]}`);
    }
    case "getIndexes":
      noChain();
      return cmd(`{"listIndexes": ${c}}`);
    case "dropIndex": {
      noChain();
      if (a[0] === undefined) throw new ShellError("needString", "index");
      return cmd(`{"dropIndexes": ${c}, "index": ${a[0]}}`);
    }
    case "dropIndexes":
      noChain();
      return cmd(`{"dropIndexes": ${c}, "index": ${a[0] ?? '"*"'}}`, a[0] === undefined ? { risk: "dropIndexes", target: coll } : {});
    case "stats":
      noChain();
      return cmd(`{"collStats": ${c}}`);
    case "drop":
      noChain();
      return cmd(`{"drop": ${c}}`, { risk: "dropCollection", target: coll });
    case "renameCollection": {
      noChain();
      const to = asString(a[0], "name");
      return { op: "command", database: "admin", command: `{"renameCollection": ${json(`${db}.${coll}`)}, "to": ${json(`${db}.${to}`)}}` };
    }
    default:
      throw new ShellError("unknownMethod", method);
  }
}

/** `db.users` or `db.getCollection("my-coll")` (names that are not identifiers). */
export function collectionRef(name: string): string {
  return /^[A-Za-z_$][\w$]*$/.test(name) && !DB_METHODS.includes(name) ? `db.${name}` : `db.getCollection(${json(name)})`;
}
