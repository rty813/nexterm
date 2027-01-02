// Mirror db/tools::Request. The write commands take the original options,
// a server-generated preview stamp, and a selection, never SQL or row values.
export type Tool = "schema" | "data" | "transfer" | "dictionary";
export interface ToolStart {
  tool: Tool;
  database: string;
  schema: string;
  table?: string;
}

export interface Endpoint {
  paneId: string;
  database: string;
  schema: string;
}

export interface Pair {
  name: string;
  target: string;
  renames?: [string, string][];
}

export interface Filter {
  column: string;
  op: "=" | "<>" | "<" | ">" | "<=" | ">=" | "LIKE" | "isNull" | "notNull";
  value: string;
}

export interface DataOptions {
  key?: string[];
  exclude?: string[];
  filters?: Filter[];
}

export interface CopyOptions {
  create: boolean;
  data: boolean;
  /** With `create`: drop existing targets first. Runs as `replace`, not `copy`. */
  replace?: boolean;
  filters?: Filter[];
}

export type FileFormat = "sql" | "markdown" | "html" | "xlsx";
export interface FileOptions {
  format: FileFormat;
  structure: boolean;
  data: boolean;
  english: boolean;
  filters?: Filter[];
}

export interface Columns {
  keys: string[][];
  columns: string[];
  skipped: string[];
}

export interface SchemaChange {
  kind: "table" | "column" | "rename" | "index" | "primary" | "foreign" | "check" | "comment";
  name: string;
  source: string | null;
  target: string | null;
  sql: string[];
  risk: boolean;
}

export interface SchemaComparison extends Pair {
  parents: string[];
  sourceColumns: string[];
  targetColumns: string[];
  changes: SchemaChange[];
}

export interface DataDiff {
  op: "insert" | "update" | "delete";
  source: string[] | null;
  target: string[] | null;
  changed: number[];
  sql: string;
  abbreviated: boolean;
}

export interface DataComparison {
  stamp: string;
  columns: string[];
  skipped: string[];
  key: string[];
  equal: number;
  rows: DataDiff[];
}

export interface DataSummary {
  key: string[];
  skipped: string[];
  equal: number;
  insert: number;
  update: number;
  delete: number;
  error: string | null;
}

export interface CopyPlan {
  stamp: string;
  /** Replacing an existing target: the statement that drops it, and the rows it holds. */
  drop: string | null;
  discarded: number;
  ddl: string[];
  query: string;
  columns: string[];
  rows: number;
  identity: boolean;
  parents: string[];
}

export interface ToolProgress {
  table: string;
  rows: number;
  side: "schema" | "source" | "target" | "apply" | "copy" | "export";
}

interface PairRequest {
  source: Endpoint;
  target: Endpoint;
  pair: Pair;
}
export type ToolRequest =
  | { action: "schema"; source: Endpoint; target: Endpoint; pairs: Pair[] }
  | { action: "overview"; source: Endpoint; target: Endpoint; pairs: Pair[] }
  | (PairRequest & { action: "columns" })
  | (PairRequest & { action: "compare"; options: DataOptions })
  | (PairRequest & { action: "apply"; options: DataOptions; stamp: string; selected: number[]; allowDelete: boolean })
  | { action: "copyPlan"; source: Endpoint; target: Endpoint; pairs: Pair[]; options: CopyOptions }
  | (PairRequest & { action: "copy"; options: CopyOptions; stamp: string })
  | { action: "replace"; source: Endpoint; target: Endpoint; pairs: Pair[]; options: CopyOptions; stamps: string[] }
  | { action: "export"; source: Endpoint; names: string[]; path: string; options: FileOptions };

export interface Results {
  schema: SchemaComparison[];
  overview: DataSummary[];
  columns: Columns;
  compare: DataComparison;
  apply: { rows: number };
  copyPlan: CopyPlan[];
  copy: { rows: number };
  replace: { rows: number };
  export: { rows: number };
}
