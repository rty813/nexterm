// Database sessions: engines, default ports, labels and connection URLs.
import type { DbConfig, DbEngine, SessionConfig } from "../types/domain";

export const DB_ENGINES: DbEngine[] = ["mysql", "postgres", "sqlserver", "sqlite", "redis", "mongodb", "clickhouse"];

export const DB_ENGINE_LABELS: Record<DbEngine, string> = {
  mysql: "MySQL",
  postgres: "PostgreSQL",
  sqlite: "SQLite",
  sqlserver: "SQL Server",
  redis: "Redis",
  mongodb: "MongoDB",
  clickhouse: "ClickHouse",
};

export const DB_DEFAULT_PORTS: Record<DbEngine, number> = {
  mysql: 3306,
  postgres: 5432,
  sqlite: 0,
  sqlserver: 1433,
  redis: 6379,
  mongodb: 27017,
  clickhouse: 8123,
};

/** Servers that speak an engine's protocol. */
export const DB_VARIANTS: Partial<Record<DbEngine, { id: string; label: string; port?: number }[]>> = {
  mysql: [
    { id: "mariadb", label: "MariaDB" },
    { id: "tidb", label: "TiDB", port: 4000 },
    { id: "oceanbase", label: "OceanBase (MySQL)", port: 2881 },
    { id: "doris", label: "Apache Doris", port: 9030 },
    { id: "starrocks", label: "StarRocks", port: 9030 },
  ],
  postgres: [
    { id: "redshift", label: "Amazon Redshift", port: 5439 },
    { id: "opengauss", label: "openGauss", port: 5432 },
    { id: "greenplum", label: "Greenplum" },
  ],
};

export const DEFAULT_DB: DbConfig = { engine: "mysql", variant: "", database: "", file: "", readOnly: false, tls: null, options: null };

export function isDatabaseSession(s: Pick<SessionConfig, "protocol"> | undefined | null): boolean {
  return s?.protocol === "database";
}

export function dbConfigOf(s: Pick<SessionConfig, "db">): DbConfig {
  return { ...DEFAULT_DB, ...(s.db ?? {}) };
}

/** The port a variant listens on by default. */
export function dbDefaultPort(engine: DbEngine, variant = ""): number {
  return DB_VARIANTS[engine]?.find((v) => v.id === variant)?.port ?? DB_DEFAULT_PORTS[engine];
}

export function dbEngineLabel(cfg: Pick<DbConfig, "engine" | "variant">): string {
  const v = DB_VARIANTS[cfg.engine]?.find((x) => x.id === cfg.variant);
  return v?.label ?? DB_ENGINE_LABELS[cfg.engine] ?? cfg.engine;
}

function baseName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

/** "MySQL root@db:3306/app" style summary (session lists, tab tooltips). */
export function dbTargetSummary(s: Pick<SessionConfig, "host" | "port" | "username" | "db">): string {
  const cfg = dbConfigOf(s);
  if (cfg.engine === "sqlite") return `SQLite ${cfg.file}`;
  const uri = typeof cfg.options?.uri === "string" ? cfg.options.uri : "";
  if (uri) return `${dbEngineLabel(cfg)} ${redactUri(uri)}`;
  const user = s.username ? `${s.username}@` : "";
  const port = s.port && s.port !== dbDefaultPort(cfg.engine, cfg.variant) ? `:${s.port}` : "";
  const database = cfg.database ? `/${cfg.database}` : "";
  return `${dbEngineLabel(cfg)} ${user}${s.host}${port}${database}`;
}

export function dbFallbackLabel(s: Pick<SessionConfig, "host" | "port" | "username" | "db">): string {
  const cfg = dbConfigOf(s);
  if (cfg.engine === "sqlite") return cfg.file ? baseName(cfg.file) : "SQLite";
  const host = s.host || "localhost";
  return `${DB_ENGINE_LABELS[cfg.engine]} ${host}${cfg.database ? `/${cfg.database}` : ""}`;
}

/** A connection string with its password replaced. */
export function redactUri(uri: string): string {
  return uri.replace(/^([a-z][a-z0-9+.-]*:\/\/[^:/@]+):[^@/]*@/i, "$1:***@");
}

const SCHEMES: Record<string, DbEngine> = {
  mysql: "mysql",
  mariadb: "mysql",
  postgres: "postgres",
  postgresql: "postgres",
  pg: "postgres",
  sqlserver: "sqlserver",
  mssql: "sqlserver",
  redis: "redis",
  rediss: "redis",
  mongodb: "mongodb",
  "mongodb+srv": "mongodb",
  clickhouse: "clickhouse",
  sqlite: "sqlite",
};

export interface ParsedDbUrl {
  host: string;
  port: number;
  username: string;
  password?: string;
  db: DbConfig;
}

/**
 * Parse a connection URL: `mysql://user:pass@host:3306/db`, `postgres://...?sslmode=require`,
 * `redis://:pass@host/2`, `rediss://...`, `mongodb://...` / `mongodb+srv://...`
 * (kept as the connection string, without the password), `sqlite:///C:/path.db`. Null when
 * it is not one.
 */
export function parseDbUrl(input: string): ParsedDbUrl | null {
  const text = input.trim();
  const m = /^([a-z][a-z0-9+.-]*):\/\/(.*)$/i.exec(text);
  if (!m) return null;
  const scheme = m[1].toLowerCase();
  const engine = SCHEMES[scheme];
  if (!engine) return null;
  const db: DbConfig = { ...DEFAULT_DB, engine, variant: scheme === "mariadb" ? "mariadb" : "" };
  if (engine === "sqlite") {
    const file = decodeURIComponent(m[2].replace(/^\/(?=[A-Za-z]:)/, ""));
    return { host: "", port: 0, username: "", db: { ...db, file } };
  }
  let rest = m[2];
  let query = "";
  const q = rest.indexOf("?");
  if (q >= 0) {
    query = rest.slice(q + 1);
    rest = rest.slice(0, q);
  }
  const slash = rest.indexOf("/");
  const authority = slash >= 0 ? rest.slice(0, slash) : rest;
  const path = slash >= 0 ? decodeURIComponent(rest.slice(slash + 1)) : "";
  const at = authority.lastIndexOf("@");
  const userinfo = at >= 0 ? authority.slice(0, at) : "";
  const hostPart = at >= 0 ? authority.slice(at + 1) : authority;
  const colon = userinfo.indexOf(":");
  const username = decodeURIComponent(colon >= 0 ? userinfo.slice(0, colon) : userinfo);
  const password = colon >= 0 ? decodeURIComponent(userinfo.slice(colon + 1)) : undefined;
  const params = new URLSearchParams(query);
  if (engine === "mongodb") {
    // Several hosts, SRV and options: keep the URL (without its secret) as the connection string.
    const uri = `${scheme}://${username ? `${encodeURIComponent(username)}@` : ""}${hostPart}${slash >= 0 ? `/${rest.slice(slash + 1)}` : ""}${query ? `?${query}` : ""}`;
    const first = hostPart.split(",")[0];
    const hm = /^(\[[^\]]+\]|[^:]+)(?::(\d+))?$/.exec(first);
    return {
      host: hm ? hm[1] : first,
      port: hm?.[2] ? Number(hm[2]) : 27017,
      username,
      password,
      db: { ...db, database: path, options: { uri } },
    };
  }
  const hm = /^(\[[^\]]+\]|[^:]*)(?::(\d+))?$/.exec(hostPart);
  if (!hm) return null;
  const host = hm[1].replace(/^\[|\]$/g, "");
  const port = hm[2] ? Number(hm[2]) : DB_DEFAULT_PORTS[engine];
  const out: ParsedDbUrl = { host, port, username, password, db: { ...db, database: path } };
  if (engine === "redis") {
    out.db = { ...out.db, database: "", options: { db: Number(path) || 0 } };
    if (scheme === "rediss") out.db.tls = { mode: "require", caFile: "", clientCert: "", clientKey: "" };
  }
  const sslmode = (params.get("sslmode") ?? params.get("ssl-mode") ?? "").toLowerCase();
  const tlsMode = ({ disable: "disable", disabled: "disable", prefer: "prefer", preferred: "prefer", require: "require", required: "require", "verify-ca": "verify-ca", verify_ca: "verify-ca", "verify-full": "verify-full", verify_identity: "verify-full" } as const)[sslmode];
  if (tlsMode) out.db.tls = { mode: tlsMode, caFile: "", clientCert: "", clientKey: "" };
  if (engine === "clickhouse" && (params.get("secure") === "true" || params.get("https") === "true")) out.db.options = { https: true };
  return out;
}

/** A quick-connect session for a database URL. */
export function dbSessionFromUrl(input: string, id: string): SessionConfig | null {
  const p = parseDbUrl(input);
  if (!p) return null;
  const session: SessionConfig = {
    id,
    label: "",
    group: "",
    protocol: "database",
    host: p.host,
    port: p.port,
    username: p.username,
    authType: "password",
    password: p.password,
    term: "xterm-256color",
    keepAliveSecs: 60,
    db: p.db,
  };
  session.label = dbFallbackLabel(session);
  return session;
}
