import React, { useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { useTranslation } from "react-i18next";

/** A path in a document: field names and array positions. */
export type JsonPath = (string | number)[];

interface Props {
  value: unknown;
  /** Levels open at first (the document itself is level 0). */
  openDepth?: number;
  /** Right-click on a field: its path and value. */
  onMenu?: (e: React.MouseEvent, path: JsonPath, value: unknown) => void;
  className?: string;
}

/** An Extended JSON scalar shown as one value: ObjectId("…"), ISODate("…"), numbers. */
export function extScalar(v: unknown): { text: string; kind: string } | null {
  if (v === null) return { text: "null", kind: "null" };
  if (typeof v === "string") return { text: JSON.stringify(v), kind: "string" };
  if (typeof v === "number") return { text: String(v), kind: "number" };
  if (typeof v === "boolean") return { text: String(v), kind: "bool" };
  if (typeof v !== "object" || Array.isArray(v)) return null;
  const o = v as Record<string, unknown>;
  const keys = Object.keys(o);
  if (keys.length === 1 && typeof o.$oid === "string") return { text: `ObjectId("${o.$oid}")`, kind: "objectid" };
  if (keys.length === 1 && "$date" in o) {
    const d = o.$date as unknown;
    const text = typeof d === "string" ? d : typeof d === "object" && d && "$numberLong" in d ? new Date(Number((d as { $numberLong: string }).$numberLong)).toISOString() : JSON.stringify(d);
    return { text: `ISODate("${text}")`, kind: "date" };
  }
  for (const k of ["$numberLong", "$numberInt", "$numberDouble", "$numberDecimal"]) {
    if (keys.length === 1 && typeof o[k] === "string") return { text: o[k] as string, kind: "number" };
  }
  if ("$binary" in o) return { text: `Binary(${JSON.stringify(o.$binary)})`, kind: "binary" };
  if (keys.length === 1 && typeof o.$uuid === "string") return { text: `UUID("${o.$uuid}")`, kind: "binary" };
  return null;
}

const Node: React.FC<{
  name?: string | number;
  value: unknown;
  path: JsonPath;
  depth: number;
  openDepth: number;
  last: boolean;
  onMenu?: Props["onMenu"];
}> = ({ name, value, path, depth, openDepth, last, onMenu }) => {
  const { t } = useTranslation();
  const [open, setOpen] = useState(depth < openDepth);
  const key =
    name === undefined ? null : typeof name === "number" ? <span className="j-index">{name}</span> : <span className="j-key">{JSON.stringify(name)}</span>;
  const menu = onMenu && path.length > 0 ? (e: React.MouseEvent) => (e.preventDefault(), e.stopPropagation(), onMenu(e, path, value)) : undefined;
  const scalar = extScalar(value);
  if (scalar) {
    return (
      <div className="db-jt-row" style={{ paddingLeft: depth * 16 + 14 }} onContextMenu={menu}>
        {key}
        {key && <span className="j-punct">: </span>}
        <span className={`j-${scalar.kind}`}>{scalar.text}</span>
        {!last && <span className="j-punct">,</span>}
      </div>
    );
  }
  const isArray = Array.isArray(value);
  const entries: [string | number, unknown][] = isArray ? (value as unknown[]).map((v, i) => [i, v]) : Object.entries((value ?? {}) as Record<string, unknown>);
  const [l, r] = isArray ? ["[", "]"] : ["{", "}"];
  return (
    <>
      <div className="db-jt-row db-jt-branch" style={{ paddingLeft: depth * 16 }} onClick={() => setOpen((o) => !o)} onContextMenu={menu}>
        <span className="db-jt-toggle">{entries.length ? open ? <ChevronDown size={11} /> : <ChevronRight size={11} /> : null}</span>
        {key}
        {key && <span className="j-punct">: </span>}
        <span className="j-punct">{l}</span>
        {(!open || !entries.length) && (
          <>
            {entries.length > 0 && <span className="db-jt-more">{t(isArray ? "db.json.items" : "db.json.fields", { count: entries.length })}</span>}
            <span className="j-punct">{r}</span>
            {!last && <span className="j-punct">,</span>}
          </>
        )}
      </div>
      {open && entries.length > 0 && (
        <>
          {entries.map(([k, v], i) => (
            <Node key={k} name={k} value={v} path={[...path, k]} depth={depth + 1} openDepth={openDepth} last={i === entries.length - 1} onMenu={onMenu} />
          ))}
          <div className="db-jt-row" style={{ paddingLeft: depth * 16 + 14 }}>
            <span className="j-punct">{r}</span>
            {!last && <span className="j-punct">,</span>}
          </div>
        </>
      )}
    </>
  );
};

/** A document as a tree: objects and arrays open and close with a click. */
export const JsonTree: React.FC<Props> = ({ value, openDepth = 2, onMenu, className }) => (
  <div className={`db-json db-jt ${className ?? ""}`}>
    <Node value={value} path={[]} depth={0} openDepth={openDepth} last onMenu={onMenu} />
  </div>
);
