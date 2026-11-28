import React, { useMemo } from "react";
import { jsonTokens } from "../utils/jsonTokens";

/** A JSON value, pretty-printed and coloured by type (same colours as the result grid). */
export const JsonView: React.FC<{ value: unknown; className?: string }> = ({ value, className }) => {
  const tokens = useMemo(() => jsonTokens(JSON.stringify(value, null, 2) ?? "undefined"), [value]);
  return (
    <pre className={`db-json ${className ?? ""}`}>
      {tokens.map((t, i) => (t.kind === "punct" ? t.text : <span key={i} className={`j-${t.kind}`}>{t.text}</span>))}
    </pre>
  );
};
