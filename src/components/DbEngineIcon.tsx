import React from "react";
import { Database } from "lucide-react";
import {
  siApachedoris,
  siClickhouse,
  siMariadb,
  siMongodb,
  siMysql,
  siOceanbase,
  siPostgresql,
  siRedis,
  siSqlite,
  siTidb,
  type SimpleIcon,
} from "simple-icons";
import type { DbConfig } from "../types/domain";
import { dbEngineLabel } from "../utils/dbSession";

/** A logo and the colour it is drawn in (brand colours, lightened where they vanish on dark themes). */
type Logo = { icon: SimpleIcon; color: string; path?: string; viewBox?: string; stroke?: number };

/** The MySQL logo without its wordmark (the dolphin alone reads at 12–16 px). */
const MYSQL_DOLPHIN = siMysql.path
  .split(/(?=M)/)
  .filter((_, i) => i !== 1)
  .join("");

const LOGOS: Record<string, Logo> = {
  mysql: { icon: siMysql, color: "#4f8cc0", path: MYSQL_DOLPHIN, viewBox: "9.6 3.5 15.6 15.6", stroke: 0.45 },
  mariadb: { icon: siMariadb, color: "#c0765a" },
  tidb: { icon: siTidb, color: "#e8361d" },
  oceanbase: { icon: siOceanbase, color: "#1a8cff" },
  doris: { icon: siApachedoris, color: "#6b74f0" },
  postgres: { icon: siPostgresql, color: "#5a83e8" },
  mongodb: { icon: siMongodb, color: "#4fb04f" },
  redis: { icon: siRedis, color: "#ff4438" },
  sqlite: { icon: siSqlite, color: "#3f9bd1" },
  clickhouse: { icon: siClickhouse, color: "#e8b800" },
};

/** The logo of a database session's engine (or of its compatible server, e.g. MariaDB, TiDB). */
export const DbEngineIcon: React.FC<{ db?: Pick<DbConfig, "engine" | "variant"> | null; size?: number }> = ({ db, size = 14 }) => {
  if (!db) return <Database size={size} />;
  if (db.engine === "sqlserver") return <SqlServerMark size={size} />;
  const logo = (db.variant && LOGOS[db.variant]) || LOGOS[db.engine];
  if (!logo) return <Database size={size} />;
  return (
    <svg width={size} height={size} viewBox={logo.viewBox ?? "0 0 24 24"} fill={logo.color} role="img" aria-label={dbEngineLabel(db)}>
      <path d={logo.path ?? logo.icon.path} stroke={logo.stroke ? logo.color : undefined} strokeWidth={logo.stroke} strokeLinejoin="round" />
    </svg>
  );
};

/** SQL Server has no logo in simple-icons: a stack of disks in its red. */
const SqlServerMark: React.FC<{ size: number }> = ({ size }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" role="img" aria-label="SQL Server">
    <ellipse cx="12" cy="5" rx="8" ry="3" fill="#e0453a" />
    <path d="M4 5v5c0 1.7 3.6 3 8 3s8-1.3 8-3V5c0 1.7-3.6 3-8 3S4 6.7 4 5z" fill="#c4302b" />
    <path d="M4 12v6c0 1.7 3.6 3 8 3s8-1.3 8-3v-6c0 1.7-3.6 3-8 3s-8-1.3-8-3z" fill="#a52521" />
  </svg>
);
