// Engine differences the frontend needs: quoting names, the editor and formatter dialects,
// and the schema used by completion.
import type { DbEngine } from "../types/domain";

/** Quote a name for `engine` when it is not a plain identifier (completion inserts). */
export function quoteIdent(engine: DbEngine, name: string): string {
  if (/^[A-Za-z_][A-Za-z0-9_]*$/.test(name) && !RESERVED.has(name.toUpperCase())) return name;
  switch (engine) {
    case "mysql":
    case "clickhouse":
      return `\`${name.replace(/`/g, "``")}\``;
    case "sqlserver":
      return `[${name.replace(/]/g, "]]")}]`;
    default:
      return `"${name.replace(/"/g, '""')}"`;
  }
}

/** Always quoted (filters built from a column header). */
export function quoteAlways(engine: DbEngine, name: string): string {
  switch (engine) {
    case "mysql":
    case "clickhouse":
      return `\`${name.replace(/`/g, "``")}\``;
    case "sqlserver":
      return `[${name.replace(/]/g, "]]")}]`;
    default:
      return `"${name.replace(/"/g, '""')}"`;
  }
}

export function quoteString(engine: DbEngine, s: string): string {
  let out = s.replace(/'/g, "''");
  if (engine === "mysql" || engine === "clickhouse") out = out.replace(/\\/g, "\\\\");
  return engine === "sqlserver" ? `N'${out}'` : `'${out}'`;
}

const RESERVED = new Set([
  "SELECT", "FROM", "WHERE", "ORDER", "GROUP", "BY", "TABLE", "USER", "KEY", "INDEX", "DESC", "ASC", "LIMIT", "OFFSET",
  "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "ON", "AS", "AND", "OR", "NOT", "NULL", "IN", "IS", "CASE", "WHEN", "THEN",
  "ELSE", "END", "UNION", "ALL", "DISTINCT", "INSERT", "UPDATE", "DELETE", "VALUES", "SET", "CREATE", "DROP", "ALTER",
  "PRIMARY", "FOREIGN", "REFERENCES", "DEFAULT", "CHECK", "COLUMN", "CONSTRAINT", "GRANT", "HAVING", "INTO", "LIKE",
  "BETWEEN", "EXISTS", "TO", "WITH", "ORDER", "RANGE", "ROW", "ROWS", "COUNT", "DATE", "TIME", "TIMESTAMP", "LEVEL",
]);

/** The sql-formatter language for an engine and variant. */
export function formatterLanguage(engine: DbEngine, variant = ""): string {
  if (engine === "mysql") return variant === "mariadb" ? "mariadb" : variant === "tidb" ? "tidb" : "mysql";
  if (engine === "postgres") return variant === "redshift" ? "redshift" : "postgresql";
  if (engine === "sqlserver") return "transactsql";
  if (engine === "sqlite") return "sqlite";
  if (engine === "clickhouse") return "clickhouse";
  return "sql";
}

export interface SchemaTable {
  name: string;
  /** Schema (PostgreSQL / SQL Server) or database (MySQL / ClickHouse) it is in. */
  parent: string;
  columns: string[];
  kind: string;
}

/**
 * The completion namespace for `@codemirror/lang-sql`: tables of the current schema at the
 * top level (so `SELECT * FROM t` completes), and every table again under its parent
 * (so `parent.t` and `t.col` complete).
 */
export function completionSchema(engine: DbEngine, tables: SchemaTable[], current: string): Record<string, unknown> {
  const top: Record<string, unknown> = {};
  const byParent: Record<string, Record<string, unknown>> = {};
  for (const t of tables) {
    const cols = t.columns.map((c) => ({ label: quoteIdent(engine, c), type: "property" }));
    const entry = { self: { label: quoteIdent(engine, t.name), type: t.kind === "view" ? "class" : "type", detail: t.parent }, children: cols };
    if (t.parent === current || !t.parent) top[t.name] = entry;
    (byParent[t.parent] ??= {})[t.name] = entry;
  }
  for (const [p, children] of Object.entries(byParent)) {
    if (!p || p in top) continue;
    top[p] = { self: { label: quoteIdent(engine, p), type: "namespace" }, children };
  }
  return top;
}
